//! Access to cluster objects which could not be deserialized

use std::{borrow::Cow, fmt::Debug, marker::PhantomData};

use serde::Deserialize;
use snafu::{OptionExt, ResultExt, Snafu};
use strum::{EnumDiscriminants, IntoStaticStr};

use crate::{
    client::Client,
    k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta,
    kube::{
        Resource,
        core::{NamespaceResourceScope, error_boundary::InvalidObject},
    },
    status::condition::{ClusterCondition, HasStatusCondition},
};

#[derive(Snafu, Debug, EnumDiscriminants)]
#[strum_discriminants(derive(IntoStaticStr))]
pub enum Error {
    #[snafu(display("the invalid {kind} has no name"))]
    MissingName { kind: String },

    #[snafu(display("the invalid {kind} has no namespace"))]
    MissingNamespace { kind: String },

    #[snafu(display("failed to get the metadata and the status of the invalid {kind}"))]
    GetCluster {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
        kind: String,
    },
}

type Result<T, E = Error> = std::result::Result<T, E>;

/// The metadata and the status of a cluster of kind `K` whose spec could not be deserialized.
///
/// It is a [`Resource`] of the same kind as `K`, so it can be used to list the deployed resources
/// of the cluster and to patch its status.
#[derive(Clone, Debug, Deserialize)]
#[serde(bound = "")]
pub struct InvalidCluster<K> {
    metadata: ObjectMeta,

    status: Option<InvalidClusterStatus>,

    #[serde(skip)]
    kind: PhantomData<K>,
}

/// The part of the status which is the same for all clusters
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvalidClusterStatus {
    #[serde(default)]
    conditions: Vec<ClusterCondition>,
}

impl<K> InvalidCluster<K>
where
    K: Clone + Debug + Resource<DynamicType = (), Scope = NamespaceResourceScope>,
{
    /// Fetches the cluster, because the [`InvalidObject`] contains only the metadata.
    pub async fn get(client: &Client, invalid_object: &InvalidObject) -> Result<Self> {
        let kind = K::kind(&());

        let name = invalid_object
            .metadata
            .name
            .as_deref()
            .context(MissingNameSnafu {
                kind: kind.as_ref(),
            })?;
        let namespace =
            invalid_object
                .metadata
                .namespace
                .as_deref()
                .context(MissingNamespaceSnafu {
                    kind: kind.as_ref(),
                })?;

        client
            .get::<Self>(name, namespace)
            .await
            .context(GetClusterSnafu {
                kind: kind.as_ref(),
            })
    }
}

impl<K> Resource for InvalidCluster<K>
where
    K: Resource<DynamicType = ()>,
{
    type DynamicType = ();
    type Scope = K::Scope;

    fn kind(dynamic_type: &()) -> Cow<'_, str> {
        K::kind(dynamic_type)
    }

    fn group(dynamic_type: &()) -> Cow<'_, str> {
        K::group(dynamic_type)
    }

    fn version(dynamic_type: &()) -> Cow<'_, str> {
        K::version(dynamic_type)
    }

    fn plural(dynamic_type: &()) -> Cow<'_, str> {
        K::plural(dynamic_type)
    }

    fn meta(&self) -> &ObjectMeta {
        &self.metadata
    }

    fn meta_mut(&mut self) -> &mut ObjectMeta {
        &mut self.metadata
    }
}

impl<K> HasStatusCondition for InvalidCluster<K> {
    fn conditions(&self) -> Vec<ClusterCondition> {
        self.status
            .as_ref()
            .map(|status| status.conditions.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use schemars::JsonSchema;
    use serde::Serialize;
    use serde_json::json;

    use super::*;
    use crate::{
        kube::{CustomResource, ResourceExt},
        status::condition::{ClusterConditionStatus, ClusterConditionType},
    };

    #[derive(Clone, CustomResource, Debug, Deserialize, JsonSchema, Serialize)]
    #[kube(
        group = "test.stackable.tech",
        version = "v1alpha1",
        kind = "TestCluster",
        namespaced
    )]
    struct TestClusterSpec {
        replicas: u16,
    }

    type InvalidTestCluster = InvalidCluster<TestCluster>;

    #[test]
    fn invalid_spec_is_ignored() {
        let invalid_cluster: InvalidTestCluster = serde_json::from_value(json!({
            "apiVersion": "test.stackable.tech/v1alpha1",
            "kind": "TestCluster",
            "metadata": {
                "name": "simple",
                "namespace": "default",
                "uid": "c27b3971-ca72-42c1-80a3-abdfc1db0b0e",
                "generation": 3
            },
            "spec": {
                "replicas": "not a number"
            },
            "status": {
                "conditions": [
                    {
                        "type": "Available",
                        "status": "True",
                        "message": "All StatefulSets are available."
                    }
                ],
                "observedGeneration": 2,
                "otherField": "ignored"
            }
        }))
        .expect("the metadata and the status should be deserializable");

        assert_eq!("simple", invalid_cluster.name_any());
        assert_eq!(Some(3), invalid_cluster.meta().generation);

        let conditions = invalid_cluster.conditions();
        assert_eq!(1, conditions.len());
        assert_eq!(ClusterConditionType::Available, conditions[0].type_);
        assert_eq!(ClusterConditionStatus::True, conditions[0].status);
    }

    #[test]
    fn missing_status_has_no_conditions() {
        let invalid_cluster: InvalidTestCluster = serde_json::from_value(json!({
            "metadata": {
                "name": "simple"
            }
        }))
        .expect("the metadata should be deserializable");

        assert_eq!(Vec::<ClusterCondition>::new(), invalid_cluster.conditions());
    }

    #[test]
    fn resource_is_of_the_same_kind() {
        assert_eq!("TestCluster", InvalidTestCluster::kind(&()));
        assert_eq!("test.stackable.tech", InvalidTestCluster::group(&()));
        assert_eq!("v1alpha1", InvalidTestCluster::version(&()));
        assert_eq!("testclusters", InvalidTestCluster::plural(&()));
    }
}
