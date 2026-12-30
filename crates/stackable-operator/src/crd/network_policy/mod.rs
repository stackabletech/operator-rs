//! Configuration of the NetworkPolicies an operator creates for a stacklet.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::versioned::versioned;

#[versioned(version(name = "v1alpha1"))]
pub mod versioned {
    /// [NetworkPolicies](DOCS_BASE_URL_PLACEHOLDER/concepts/operations/network_policies) the
    /// operator creates for this stacklet: one per role. Pods of the stacklet reach each other on
    /// all ports, client and metrics ports are open to everyone, all other ports are closed. Only
    /// incoming traffic is restricted.
    #[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct NetworkPolicies {
        /// Whether the operator creates NetworkPolicies for this stacklet. Defaults to
        /// `false` unless the operator runs with `--network-policies-operator-default`.
        /// Setting it to `false` deletes the NetworkPolicies the operator created.
        pub enabled: Option<bool>,
    }
}

impl v1alpha1::NetworkPolicies {
    /// Whether the operator creates NetworkPolicies: `enabled` if the stacklet sets it, otherwise
    /// `operator_default`, which operators take from
    /// [`crate::cli::NetworkPolicyOptions::network_policies_operator_default`].
    ///
    /// `enabled` has no default in the CRD schema: the API server writes schema defaults
    /// into the objects it stores, so with a default of `false` "not set" could no longer be
    /// differentiated from "switched off".
    pub fn is_enabled(&self, operator_default: bool) -> bool {
        self.enabled.unwrap_or(operator_default)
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
    #[case::not_set("{}", None)]
    #[case::null(r#"{"enabled": null}"#, None)]
    #[case::enabled(r#"{"enabled": true}"#, Some(true))]
    #[case::disabled(r#"{"enabled": false}"#, Some(false))]
    fn deserialize(#[case] input: &str, #[case] enabled: Option<bool>) {
        let network_policies: NetworkPolicies =
            serde_json::from_str(input).expect("the input should be valid");

        assert_eq!(enabled, network_policies.enabled);
    }

    /// A value the stacklet sets wins over the operator default in both directions, an unset one
    /// inherits it.
    #[rstest]
    #[case::not_set_default_off(None, false, false)]
    #[case::not_set_default_on(None, true, true)]
    #[case::enabled_default_off(Some(true), false, true)]
    #[case::enabled_default_on(Some(true), true, true)]
    #[case::disabled_default_off(Some(false), false, false)]
    #[case::disabled_default_on(Some(false), true, false)]
    fn stacklet_setting_wins_over_operator_default(
        #[case] enabled: Option<bool>,
        #[case] operator_default: bool,
        #[case] expected: bool,
    ) {
        assert_eq!(
            expected,
            NetworkPolicies { enabled }.is_enabled(operator_default)
        );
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
