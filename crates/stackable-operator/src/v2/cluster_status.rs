//! Updates of the cluster status which are the same for all operators

use std::fmt::Debug;

use serde::de::DeserializeOwned;
use snafu::{ResultExt, Snafu};

use crate::{
    client::{Client, GetApi},
    cluster_resources::ClusterResource,
    commons::cluster_operation::ClusterOperation,
    kube::{
        Resource,
        core::{NamespaceResourceScope, error_boundary::InvalidObject},
        runtime::reflector::Lookup,
    },
    status::condition::{
        ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
        ConditionBuilder, HasStatusCondition, compute_conditions,
        operations::ClusterOperationsConditionBuilder,
    },
    v2::{
        cluster_resources::list_deployed_cluster_resources,
        invalid_cluster::{self, InvalidCluster},
        types::operator::{ControllerName, OperatorName, ProductName},
    },
};

/// Not public, because [`update_status_after_error`] only logs it.
#[derive(Snafu, Debug)]
enum Error {
    #[snafu(display("failed to get the invalid cluster"))]
    GetInvalidCluster { source: invalid_cluster::Error },

    #[snafu(display("failed to patch the status of the {kind}"))]
    PatchStatus {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
        kind: String,
    },
}

type Result<T, E = Error> = std::result::Result<T, E>;

/// Patches the conditions in the status of the cluster after a reconciliation failed.
///
/// All other status fields keep their values. `observedGeneration` therefore stays at the
/// generation which was last reconciled successfully.
///
/// The error is not part of the status. The controller publishes it as a Kubernetes Event.
///
/// If `cluster` is an [`InvalidObject`], then the cluster spec is not available:
/// `cluster_operation` is not called and the `ReconciliationPaused` condition keeps its value.
///
/// `workload_condition_builders` must be built from the deployed workloads, because nothing was
/// applied. See [`list_deployed_workloads`]. If none of them reports the availability, then no
/// workloads are deployed and the cluster is reported as `Available=False`.
///
/// A failure of this update is only logged, because the caller returns the reconciliation error.
pub async fn update_status_after_error<K>(
    client: &Client,
    cluster: &Result<K, InvalidObject>,
    cluster_operation: fn(&K) -> &ClusterOperation,
    workload_condition_builders: &[&(dyn ConditionBuilder + Sync)],
) where
    K: Clone
        + Debug
        + DeserializeOwned
        + HasStatusCondition
        + Resource<DynamicType = (), Scope = NamespaceResourceScope>,
{
    let result = async {
        match cluster {
            Ok(cluster) => {
                patch_status_after_error(
                    client,
                    cluster,
                    Some(cluster_operation(cluster)),
                    workload_condition_builders,
                )
                .await
            }
            Err(invalid_object) => {
                let cluster = InvalidCluster::<K>::get(client, invalid_object)
                    .await
                    .context(GetInvalidClusterSnafu)?;
                patch_status_after_error(client, &cluster, None, workload_condition_builders).await
            }
        }
    };

    if let Err(status_error) = result.await {
        tracing::warn!(
            error = &status_error as &dyn std::error::Error,
            "Failed to update the status after a failed reconciliation"
        );
    }
}

/// Lists the deployed workloads of type `T` which belong to the given cluster, to be used after a
/// reconciliation failed.
///
/// Returns `None` if they could not be listed. This failure is only logged, because the caller
/// returns the reconciliation error.
///
/// Only the metadata of `cluster` is used, so it may be a cluster which could not be deserialized.
pub async fn list_deployed_workloads<T: ClusterResource>(
    client: &Client,
    product_name: &ProductName,
    operator_name: &OperatorName,
    controller_name: &ControllerName,
    cluster: &impl Lookup,
) -> Option<Vec<T>> {
    let deployed = list_deployed_cluster_resources::<T>(
        client,
        product_name,
        operator_name,
        controller_name,
        cluster,
    )
    .await;

    match deployed {
        Ok(workloads) => Some(workloads),
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                kind = %T::kind(&()),
                "Failed to list the deployed workloads"
            );
            None
        }
    }
}

/// Fallible part of [`update_status_after_error`]
async fn patch_status_after_error<T>(
    client: &Client,
    cluster: &T,
    cluster_operation: Option<&ClusterOperation>,
    workload_condition_builders: &[&(dyn ConditionBuilder + Sync)],
) -> Result<()>
where
    T: DeserializeOwned + GetApi + HasStatusCondition + Resource<DynamicType = ()>,
{
    let conditions = build_cluster_conditions_after_error(
        cluster,
        cluster_operation,
        workload_condition_builders,
    );

    // An unchanged status is not patched, so that the operator does not trigger its own watch.
    if cluster.conditions() != conditions {
        // A JSON merge patch, so the status fields which are not contained keep their values.
        client
            .merge_patch_status(cluster, &serde_json::json!({ "conditions": conditions }))
            .await
            .context(PatchStatusSnafu { kind: T::kind(&()) })?;
    }

    Ok(())
}

/// Computes the conditions of the cluster after a reconciliation failed.
///
/// `Stopped` keeps its previous value, because it is not known whether the `stopped` flag of the
/// cluster spec was applied. If the reconciliation failed after the workloads were applied, then
/// `Stopped` lags behind until the next successful reconciliation.
///
/// `ReconciliationPaused` keeps its value if `cluster_operation` is `None`, i.e. if the cluster
/// spec is not available.
///
/// `Available` is `False` if no workload condition builder reports it, because no workloads are
/// deployed then.
fn build_cluster_conditions_after_error(
    cluster: &impl HasStatusCondition,
    cluster_operation: Option<&ClusterOperation>,
    workload_condition_builders: &[&(dyn ConditionBuilder + Sync)],
) -> Vec<ClusterCondition> {
    let previous_stopped = cluster
        .conditions()
        .into_iter()
        .find(|condition| condition.type_ == ClusterConditionType::Stopped);

    let cluster_operation_cond_builder =
        cluster_operation.map(ClusterOperationsConditionBuilder::new);

    let mut condition_builders: Vec<&dyn ConditionBuilder> = workload_condition_builders
        .iter()
        .map(|condition_builder| *condition_builder as &dyn ConditionBuilder)
        .collect();
    let availability_is_reported = workload_condition_builders.iter().any(|condition_builder| {
        Vec::from(condition_builder.build_conditions())
            .iter()
            .any(|condition| condition.type_ == ClusterConditionType::Available)
    });
    if !availability_is_reported {
        condition_builders.push(&NoWorkloadsConditionBuilder);
    }
    if let Some(cluster_operation_cond_builder) = &cluster_operation_cond_builder {
        condition_builders.push(cluster_operation_cond_builder);
    }

    compute_conditions(cluster, &condition_builders)
        .into_iter()
        .filter_map(|condition| {
            if condition.type_ == ClusterConditionType::Stopped {
                previous_stopped.clone()
            } else {
                Some(condition)
            }
        })
        .collect()
}

/// Reports the cluster as not available, because no workloads are deployed.
struct NoWorkloadsConditionBuilder;

impl ConditionBuilder for NoWorkloadsConditionBuilder {
    fn build_conditions(&self) -> ClusterConditionSet {
        vec![ClusterCondition {
            type_: ClusterConditionType::Available,
            status: ClusterConditionStatus::False,
            message: Some("No workloads found.".to_owned()),
            ..ClusterCondition::default()
        }]
        .into()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    struct Cluster(Vec<ClusterCondition>);

    impl HasStatusCondition for Cluster {
        fn conditions(&self) -> Vec<ClusterCondition> {
            self.0.clone()
        }
    }

    /// Builds the `Available` condition like the condition builders of the workloads.
    struct WorkloadConditionBuilder(ClusterConditionStatus);

    impl ConditionBuilder for WorkloadConditionBuilder {
        fn build_conditions(&self) -> ClusterConditionSet {
            vec![ClusterCondition {
                type_: ClusterConditionType::Available,
                status: self.0.clone(),
                ..ClusterCondition::default()
            }]
            .into()
        }
    }

    const AVAILABLE: WorkloadConditionBuilder =
        WorkloadConditionBuilder(ClusterConditionStatus::True);

    fn cluster_operation(stopped: bool, reconciliation_paused: bool) -> ClusterOperation {
        ClusterOperation {
            stopped,
            reconciliation_paused,
        }
    }

    fn reconciled_conditions(cluster_operation: &ClusterOperation) -> Vec<ClusterCondition> {
        compute_conditions(
            &Cluster(vec![]),
            &[
                &AVAILABLE,
                &ClusterOperationsConditionBuilder::new(cluster_operation),
            ],
        )
    }

    fn condition(
        conditions: &[ClusterCondition],
        type_: ClusterConditionType,
    ) -> &ClusterCondition {
        conditions
            .iter()
            .find(|condition| condition.type_ == type_)
            .expect("the condition should be set")
    }

    /// Builds no condition, like the condition builder of a workload kind which is not deployed.
    struct NotDeployedConditionBuilder;

    impl ConditionBuilder for NotDeployedConditionBuilder {
        fn build_conditions(&self) -> ClusterConditionSet {
            ClusterConditionSet::new()
        }
    }

    /// A cluster which was available must not stay available if its workloads are gone.
    #[test]
    fn failed_reconciliation_without_workloads_is_not_available() {
        let conditions = build_cluster_conditions_after_error(
            &Cluster(reconciled_conditions(&cluster_operation(false, false))),
            Some(&cluster_operation(false, false)),
            &[&NotDeployedConditionBuilder],
        );

        assert_eq!(
            ClusterConditionStatus::False,
            condition(&conditions, ClusterConditionType::Available).status
        );
    }

    #[test]
    fn failed_reconciliation_updates_the_conditions_of_the_workloads() {
        let conditions = build_cluster_conditions_after_error(
            &Cluster(reconciled_conditions(&cluster_operation(false, false))),
            Some(&cluster_operation(false, false)),
            &[&WorkloadConditionBuilder(ClusterConditionStatus::False)],
        );

        assert_eq!(
            ClusterConditionStatus::False,
            condition(&conditions, ClusterConditionType::Available).status
        );
    }

    /// The cluster spec was not applied, so a changed `stopped` flag did not take effect.
    #[rstest]
    #[case::not_stopped(false, ClusterConditionStatus::False)]
    #[case::not_started(true, ClusterConditionStatus::True)]
    fn failed_reconciliation_keeps_the_stopped_condition(
        #[case] previously_stopped: bool,
        #[case] expected_status: ClusterConditionStatus,
    ) {
        let conditions = build_cluster_conditions_after_error(
            &Cluster(reconciled_conditions(&cluster_operation(
                previously_stopped,
                false,
            ))),
            Some(&cluster_operation(!previously_stopped, false)),
            &[&AVAILABLE],
        );

        assert_eq!(
            expected_status,
            condition(&conditions, ClusterConditionType::Stopped).status
        );
    }

    /// Nothing was applied yet, so it is not known whether the cluster is stopped.
    #[test]
    fn failed_first_reconciliation_has_no_stopped_condition() {
        let conditions = build_cluster_conditions_after_error(
            &Cluster(vec![]),
            Some(&cluster_operation(false, false)),
            &[&AVAILABLE],
        );

        assert!(
            !conditions
                .iter()
                .any(|condition| condition.type_ == ClusterConditionType::Stopped)
        );
    }

    /// The operator honours the pause flag even if the reconciliation fails.
    #[test]
    fn failed_reconciliation_follows_the_paused_flag() {
        let conditions = build_cluster_conditions_after_error(
            &Cluster(reconciled_conditions(&cluster_operation(false, true))),
            Some(&cluster_operation(false, false)),
            &[&AVAILABLE],
        );

        assert_eq!(
            ClusterConditionStatus::False,
            condition(&conditions, ClusterConditionType::ReconciliationPaused).status
        );
    }

    /// The spec is not available, so only the conditions of the workloads are computed.
    #[test]
    fn invalid_cluster_keeps_the_conditions_derived_from_the_spec() {
        let previous_conditions = reconciled_conditions(&cluster_operation(false, true));

        let conditions = build_cluster_conditions_after_error(
            &Cluster(previous_conditions.clone()),
            None,
            &[&WorkloadConditionBuilder(ClusterConditionStatus::False)],
        );

        assert_eq!(
            ClusterConditionStatus::False,
            condition(&conditions, ClusterConditionType::Available).status
        );
        assert_eq!(
            condition(
                &previous_conditions,
                ClusterConditionType::ReconciliationPaused
            ),
            condition(&conditions, ClusterConditionType::ReconciliationPaused)
        );
        assert_eq!(
            condition(&previous_conditions, ClusterConditionType::Stopped),
            condition(&conditions, ClusterConditionType::Stopped)
        );
    }

    #[test]
    fn conditions_are_unchanged_if_the_reconciliation_fails_again() {
        let previous_conditions = build_cluster_conditions_after_error(
            &Cluster(vec![]),
            Some(&cluster_operation(false, false)),
            &[&AVAILABLE],
        );

        let conditions = build_cluster_conditions_after_error(
            &Cluster(previous_conditions.clone()),
            Some(&cluster_operation(false, false)),
            &[&AVAILABLE],
        );

        assert_eq!(previous_conditions, conditions);
    }
}
