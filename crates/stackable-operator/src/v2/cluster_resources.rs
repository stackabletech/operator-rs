use snafu::{OptionExt, ResultExt, Snafu};
use strum::{EnumDiscriminants, IntoStaticStr};

use super::types::{
    kubernetes::{NamespaceName, Uid},
    operator::{ClusterName, ControllerName, OperatorName, ProductName},
};
use crate::{
    client::Client,
    cluster_resources::{self, ClusterResource, ClusterResourceApplyStrategy, ClusterResources},
    deep_merger::ObjectOverrides,
    k8s_openapi::api::core::v1::ObjectReference,
    kube::runtime::reflector::Lookup,
    utils::format_full_controller_name,
    v2::{
        NameIsValidLabelValue,
        controller_utils::{self, get_namespace, get_uid},
        macros::attributed_string_type::MAX_LABEL_VALUE_LENGTH,
    },
};

#[derive(Snafu, Debug, EnumDiscriminants)]
#[strum_discriminants(derive(IntoStaticStr))]
pub enum Error {
    #[snafu(display("failed to get the metadata of the cluster"))]
    GetClusterMetadata { source: controller_utils::Error },

    #[snafu(display("the cluster has no name"))]
    MissingClusterName {},

    #[snafu(display("failed to list the deployed cluster resources"))]
    ListClusterResources {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
    },
}

type Result<T, E = Error> = std::result::Result<T, E>;

/// Infallible variant of [`crate::cluster_resources::ClusterResources::new`]
#[allow(clippy::too_many_arguments)]
pub fn cluster_resources_new<'a>(
    product_name: &ProductName,
    operator_name: &OperatorName,
    controller_name: &ControllerName,
    cluster_name: &ClusterName,
    cluster_namespace: &NamespaceName,
    cluster_uid: &Uid,
    apply_strategy: ClusterResourceApplyStrategy,
    object_overrides: &'a ObjectOverrides,
) -> ClusterResources<'a> {
    // compile-time check
    // ClusterResources::new creates a label value from the given app name by appending
    // `-operator`. For the resulting label value to be valid, it must not exceed
    // MAX_LABEL_VALUE_LENGTH.
    const _: () = assert!(
        ProductName::MAX_LENGTH + "-operator".len() <= MAX_LABEL_VALUE_LENGTH,
        "The string `<cluster_name>-operator` must not exceed the limit of Label names."
    );

    ClusterResources::new(
        &product_name.to_label_value(),
        &operator_name.to_label_value(),
        &controller_name.to_label_value(),
        &ObjectReference {
            name: Some(cluster_name.to_string()),
            namespace: Some(cluster_namespace.to_string()),
            uid: Some(cluster_uid.to_string()),
            ..Default::default()
        },
        apply_strategy,
        object_overrides,
    )
    .expect("ClusterResources should be created because the cluster object reference contains name, namespace and uid.")
}

/// Lists the deployed resources of type `T` which belong to the given cluster.
///
/// These are the resources which [`ClusterResources`] manages for the cluster, i.e. the ones with
/// the instance, name, and managed-by labels of the cluster and an owner reference to it.
///
/// Only the metadata of `cluster` is used. It does not have to be validated and nothing has to be
/// applied before, so this can be used to find out what is deployed if a reconciliation failed.
pub async fn list_deployed_cluster_resources<T: ClusterResource>(
    client: &Client,
    product_name: &ProductName,
    operator_name: &OperatorName,
    controller_name: &ControllerName,
    cluster: &impl Lookup,
) -> Result<Vec<T>> {
    // The name is not parsed as a `ClusterName`, because resources can be deployed for a cluster
    // whose name is not valid, e.g. if they were applied before the name was restricted.
    let cluster_name = cluster.name().context(MissingClusterNameSnafu)?;
    let cluster_namespace = get_namespace(cluster).context(GetClusterMetadataSnafu)?;
    let cluster_uid = get_uid(cluster).context(GetClusterMetadataSnafu)?;

    cluster_resources::list_deployed_cluster_resources(
        client,
        cluster_namespace.as_ref(),
        &cluster_name,
        &product_name.to_label_value(),
        &format_full_controller_name(
            &operator_name.to_label_value(),
            &controller_name.to_label_value(),
        ),
        cluster_uid.as_ref(),
    )
    .await
    .context(ListClusterResourcesSnafu)
}
