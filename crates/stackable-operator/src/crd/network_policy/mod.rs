//! Configuration of the NetworkPolicies an operator creates for a stacklet.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::versioned::versioned;

/// Whether the operator creates NetworkPolicies if the user doesn't set it.
const DEFAULT_ENABLED: bool = false;

#[versioned(version(name = "v1alpha1"))]
pub mod versioned {
    /// [NetworkPolicies](DOCS_BASE_URL_PLACEHOLDER/concepts/operations/network_policies) the
    /// operator creates for this stacklet: one per role. Pods of the stacklet reach each other on
    /// all ports, client and metrics ports are open to everyone, all other ports are closed. Only
    /// incoming traffic is restricted.
    #[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct NetworkPolicies {
        /// Whether the operator creates NetworkPolicies for this stacklet. Not set means the
        /// operator's default, which is currently `false`. Setting it to `false` deletes the
        /// NetworkPolicies the operator created.
        pub enabled: Option<bool>,
    }
}

impl v1alpha1::NetworkPolicies {
    /// Whether the operator creates NetworkPolicies, with an unset `enabled` resolved to the
    /// default.
    ///
    /// `enabled` has no default in the CRD schema: the API server writes schema defaults
    /// into the objects it stores, so with a default of `false` "not set" could no longer be told
    /// apart from "switched off", and the default could never change for existing stacklets.
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(DEFAULT_ENABLED)
    }
}

#[cfg(test)]
mod tests {
    use kube::{CustomResource, CustomResourceExt};
    use rstest::rstest;
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};

    use super::v1alpha1::NetworkPolicies;

    /// A stacklet spec that embeds the setting the way operators do.
    #[derive(Clone, CustomResource, Debug, Deserialize, JsonSchema, Serialize)]
    #[kube(
        group = "test.stackable.tech",
        version = "v1alpha1",
        kind = "TestCluster",
        namespaced
    )]
    #[serde(rename_all = "camelCase")]
    struct TestClusterSpec {
        #[serde(default)]
        network_policies: NetworkPolicies,
    }

    #[rstest]
    #[case::not_set("{}", None, false)]
    #[case::null(r#"{"enabled": null}"#, None, false)]
    #[case::enabled(r#"{"enabled": true}"#, Some(true), true)]
    #[case::disabled(r#"{"enabled": false}"#, Some(false), false)]
    fn deserialize(#[case] input: &str, #[case] enabled: Option<bool>, #[case] is_enabled: bool) {
        let network_policies: NetworkPolicies =
            serde_json::from_str(input).expect("the input should be valid");

        assert_eq!(enabled, network_policies.enabled);
        assert_eq!(is_enabled, network_policies.is_enabled());
    }

    #[test]
    fn missing_from_the_spec_means_not_set() {
        let spec: TestClusterSpec =
            serde_json::from_str("{}").expect("a spec without networkPolicies should be valid");

        assert_eq!(None, spec.network_policies.enabled);
    }

    /// The API server writes schema defaults into stored objects, so `enabled` must not have one,
    /// neither on the field nor in the default of the surrounding object.
    #[test]
    fn crd_schema_keeps_enabled_unset() {
        let crd = serde_json::to_value(TestCluster::crd()).expect("the CRD should be serializable");
        let network_policies = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]
            ["spec"]["properties"]["networkPolicies"];
        let enabled = &network_policies["properties"]["enabled"];

        assert_eq!("boolean", enabled["type"], "{enabled}");
        assert_eq!(true, enabled["nullable"], "{enabled}");
        assert!(enabled.get("default").is_none(), "{enabled}");
        assert!(
            network_policies["default"]["enabled"].is_null(),
            "{network_policies}"
        );
    }
}
