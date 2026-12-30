use crate::{
    builder::meta::ObjectMetaBuilder,
    k8s_openapi::{
        api::networking::v1::{
            NetworkPolicy, NetworkPolicyIngressRule, NetworkPolicyPeer, NetworkPolicyPort,
            NetworkPolicySpec,
        },
        apimachinery::pkg::{apis::meta::v1::LabelSelector, util::intstr::IntOrString},
    },
    kube::{Resource, ResourceExt},
    v2::{
        HasName, HasUid,
        builder::meta::ownerreference_from_resource,
        kvp::label::{cluster_selector, label_app_kubernetes_io_managed_by, role_selector},
        role_utils::ResourceNames,
        types::{
            common::{Port, Protocol},
            operator::{ClusterName, ControllerName, OperatorName, RoleName},
        },
    },
    validation::RFC_1123_SUBDOMAIN_MAX_LENGTH,
};

const _: () = assert!(
    ClusterName::MAX_LENGTH + 1 + RoleName::MAX_LENGTH <= RFC_1123_SUBDOMAIN_MAX_LENGTH,
    "The string `<cluster_name>-<role_name>` must not exceed the limit of NetworkPolicy names."
);

/// The direction of traffic a NetworkPolicy restricts, as Kubernetes spells it in `policyTypes`
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::Display)]
pub enum PolicyType {
    Ingress,
    Egress,
}

/// A port that a role opens to everyone, see [`build_role_network_policy`].
///
/// Only single TCP ports. Port ranges (`endPort`) are left out: some network
/// plugins that are still in use ignore them or reject the whole policy. The enum is
/// `non_exhaustive`, so that variants can be added later without breaking operators.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OpenPort {
    /// A single TCP port.
    Tcp(Port),
}

impl From<&OpenPort> for NetworkPolicyPort {
    fn from(open_port: &OpenPort) -> Self {
        match open_port {
            OpenPort::Tcp(port) => Self {
                port: Some(IntOrString::Int(port.clone().into())),
                protocol: Some(Protocol::Tcp.to_string()),
                // No `endPort`, see `OpenPort`.
                end_port: None,
            },
        }
    }
}

/// Builds the NetworkPolicy for one role of a stacklet, named `<cluster_name>-<role_name>`.
///
/// The Pods of the role accept connections
///
/// - from every Pod of the same stacklet, on all ports, and
/// - from everyone on the given `open_ports`, e.g. client and metrics ports, including clients that
///   arrive through NodePort or LoadBalancer Services,
///
/// and nothing else. Only incoming traffic is restricted. Kubernetes always allows traffic from
/// the Pod's own node, e.g. kubelet probes.
///
/// Users replace the rules with `objectOverrides`, which match by name, so the name is part of the
/// API. `resource_names.cluster_name` must match the metadata name of `owner`.
pub fn build_role_network_policy(
    owner: &(impl Resource<DynamicType = ()> + HasName + HasUid),
    resource_names: &ResourceNames,
    role_name: &RoleName,
    operator_name: &OperatorName,
    controller_name: &ControllerName,
    open_ports: &[OpenPort],
) -> NetworkPolicy {
    let role_selector = role_selector(
        &resource_names.cluster_name,
        &resource_names.product_name,
        role_name,
    );

    // A peer with only a podSelector is limited to the policy's namespace. The rule has no
    // `ports`, which means all ports: GKE Dataplane V2 rejects a protocol without a port.
    let stacklet_rule = NetworkPolicyIngressRule {
        from: Some(vec![NetworkPolicyPeer {
            pod_selector: Some(LabelSelector {
                match_labels: Some(
                    cluster_selector(&resource_names.cluster_name, &resource_names.product_name)
                        .into(),
                ),
                ..LabelSelector::default()
            }),
            ..NetworkPolicyPeer::default()
        }]),
        ports: None,
    };

    // No `from` matches all sources. `namespaceSelector: {}` would only match Pods and lock out
    // clients that arrive with node or external IPs. Without open ports the rule is left out,
    // because a rule without both `from` and `ports` would allow everything.
    let open_ports_rule = (!open_ports.is_empty()).then(|| NetworkPolicyIngressRule {
        from: None,
        ports: Some(open_ports.iter().map(NetworkPolicyPort::from).collect()),
    });

    NetworkPolicy {
        metadata: ObjectMetaBuilder::new()
            .name(format!("{}-{role_name}", resource_names.cluster_name))
            .namespace_opt(owner.namespace())
            .ownerreference(ownerreference_from_resource(owner, None, Some(true)))
            .with_labels(role_selector.clone())
            .with_label(label_app_kubernetes_io_managed_by(
                operator_name,
                controller_name,
            ))
            .build(),
        spec: Some(NetworkPolicySpec {
            pod_selector: Some(LabelSelector {
                match_labels: Some(role_selector.into()),
                ..LabelSelector::default()
            }),
            policy_types: Some(vec![PolicyType::Ingress.to_string()]),
            ingress: Some(
                [Some(stacklet_rule), open_ports_rule]
                    .into_iter()
                    .flatten()
                    .collect(),
            ),
            egress: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{OpenPort, PolicyType, build_role_network_policy};
    use crate::{
        k8s_openapi::{
            api::networking::v1::{
                NetworkPolicy, NetworkPolicyIngressRule, NetworkPolicyPeer, NetworkPolicyPort,
                NetworkPolicySpec,
            },
            apimachinery::pkg::{
                apis::meta::v1::{LabelSelector, ObjectMeta, OwnerReference},
                util::intstr::IntOrString,
            },
        },
        kube::Resource,
        v2::{
            HasName, HasUid,
            role_utils::ResourceNames,
            types::{
                common::Port,
                kubernetes::Uid,
                operator::{ClusterName, ControllerName, OperatorName, ProductName, RoleName},
            },
        },
    };

    struct Cluster {
        object_meta: ObjectMeta,
    }

    impl Cluster {
        fn new() -> Self {
            Self {
                object_meta: ObjectMeta {
                    name: Some("cluster-name".to_owned()),
                    namespace: Some("default".to_owned()),
                    uid: Some("a6b89911-d48e-4328-88d6-b9251226583d".to_owned()),
                    ..ObjectMeta::default()
                },
            }
        }
    }

    impl Resource for Cluster {
        type DynamicType = ();
        type Scope = ();

        fn kind(_dt: &Self::DynamicType) -> Cow<'_, str> {
            Cow::from("kind")
        }

        fn group(_dt: &Self::DynamicType) -> Cow<'_, str> {
            Cow::from("group")
        }

        fn version(_dt: &Self::DynamicType) -> Cow<'_, str> {
            Cow::from("version")
        }

        fn plural(_dt: &Self::DynamicType) -> Cow<'_, str> {
            Cow::from("plural")
        }

        fn meta(&self) -> &ObjectMeta {
            &self.object_meta
        }

        fn meta_mut(&mut self) -> &mut ObjectMeta {
            &mut self.object_meta
        }
    }

    impl HasName for Cluster {
        fn to_name(&self) -> String {
            self.object_meta
                .name
                .clone()
                .expect("should be set in Cluster::new")
        }
    }

    impl HasUid for Cluster {
        fn to_uid(&self) -> Uid {
            Uid::from_str_unsafe(
                &self
                    .object_meta
                    .uid
                    .clone()
                    .expect("should be set in Cluster::new"),
            )
        }
    }

    fn build(role: &str, open_ports: &[OpenPort]) -> NetworkPolicy {
        build_role_network_policy(
            &Cluster::new(),
            &ResourceNames {
                cluster_name: ClusterName::from_str_unsafe("cluster-name"),
                product_name: ProductName::from_str_unsafe("my-product"),
            },
            &RoleName::from_str_unsafe(role),
            &OperatorName::from_str_unsafe("my-operator"),
            &ControllerName::from_str_unsafe("my-controller"),
            open_ports,
        )
    }

    fn tcp(port: u16) -> NetworkPolicyPort {
        NetworkPolicyPort {
            port: Some(IntOrString::Int(port.into())),
            protocol: Some("TCP".to_owned()),
            end_port: None,
        }
    }

    fn expected(role: &str, open_ports: Option<Vec<NetworkPolicyPort>>) -> NetworkPolicy {
        let role_selector = [
            ("app.kubernetes.io/component", role),
            ("app.kubernetes.io/instance", "cluster-name"),
            ("app.kubernetes.io/name", "my-product"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));

        NetworkPolicy {
            metadata: ObjectMeta {
                labels: Some(
                    role_selector
                        .clone()
                        .into_iter()
                        .chain([(
                            "app.kubernetes.io/managed-by".to_owned(),
                            "my-operator_my-controller".to_owned(),
                        )])
                        .collect(),
                ),
                name: Some(format!("cluster-name-{role}")),
                namespace: Some("default".to_owned()),
                owner_references: Some(vec![OwnerReference {
                    api_version: "group/version".to_owned(),
                    controller: Some(true),
                    kind: "kind".to_owned(),
                    name: "cluster-name".to_owned(),
                    uid: "a6b89911-d48e-4328-88d6-b9251226583d".to_owned(),
                    ..OwnerReference::default()
                }]),
                ..ObjectMeta::default()
            },
            spec: Some(NetworkPolicySpec {
                pod_selector: Some(LabelSelector {
                    match_labels: Some(role_selector.into()),
                    ..LabelSelector::default()
                }),
                policy_types: Some(vec!["Ingress".to_owned()]),
                ingress: Some(
                    [
                        Some(NetworkPolicyIngressRule {
                            from: Some(vec![NetworkPolicyPeer {
                                pod_selector: Some(LabelSelector {
                                    match_labels: Some(
                                        [
                                            ("app.kubernetes.io/instance", "cluster-name"),
                                            ("app.kubernetes.io/name", "my-product"),
                                        ]
                                        .map(|(k, v)| (k.to_owned(), v.to_owned()))
                                        .into(),
                                    ),
                                    ..LabelSelector::default()
                                }),
                                ..NetworkPolicyPeer::default()
                            }]),
                            ports: None,
                        }),
                        open_ports.map(|ports| NetworkPolicyIngressRule {
                            from: None,
                            ports: Some(ports),
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .collect(),
                ),
                egress: None,
            }),
        }
    }

    /// Each role gets exactly its own open ports: 8443 is a client port on coordinators but
    /// internal on workers.
    #[test]
    fn each_role_opens_its_own_ports() {
        let coordinator = build(
            "coordinator",
            &[OpenPort::Tcp(Port(8443)), OpenPort::Tcp(Port(9090))],
        );
        let worker = build("worker", &[OpenPort::Tcp(Port(9090))]);

        assert_eq!(
            expected("coordinator", Some(vec![tcp(8443), tcp(9090)])),
            coordinator
        );
        assert_eq!(expected("worker", Some(vec![tcp(9090)])), worker);
    }

    /// Without open ports only the stacklet itself is allowed. An empty rule would allow
    /// everything.
    #[test]
    fn without_open_ports_only_the_stacklet_is_allowed() {
        assert_eq!(expected("worker", None), build("worker", &[]));
    }

    #[test]
    fn policy_type_fmt() {
        assert_eq!("Ingress".to_owned(), PolicyType::Ingress.to_string());
        assert_eq!("Egress".to_owned(), PolicyType::Egress.to_string());
    }
}
