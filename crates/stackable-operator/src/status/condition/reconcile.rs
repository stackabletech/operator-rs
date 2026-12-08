use crate::{
    logging::{controller::ReconcilerError, k8s_events::error_message},
    status::condition::{
        ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
        ConditionBuilder,
    },
};

/// The reason of the [`ClusterConditionType::Synced`] condition if the reconciliation is paused.
pub(super) const RECONCILIATION_PAUSED_REASON: &str = "ReconciliationPaused";

/// Builds the [`ClusterConditionType::Synced`] condition from the outcome of a reconciliation.
///
/// The condition must be built for a successful reconciliation as well. Conditions which no
/// [`ConditionBuilder`] produces are kept as they are, so a condition which is only set after a
/// failure would never be reset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconcileConditionBuilder {
    /// The reason and the message if the cluster spec was not applied.
    not_synced: Option<(String, String)>,
}

impl ConditionBuilder for ReconcileConditionBuilder {
    fn build_conditions(&self) -> ClusterConditionSet {
        vec![self.synced_condition()].into()
    }
}

impl ReconcileConditionBuilder {
    /// Creates the builder for a successful reconciliation.
    pub const fn synced() -> Self {
        Self { not_synced: None }
    }

    /// Creates the builder for a cluster whose reconciliation is paused.
    ///
    /// A paused cluster is not synced, because the cluster spec is not applied. The condition is
    /// still good, see [`ClusterCondition::is_good`].
    pub fn reconciliation_paused() -> Self {
        Self {
            not_synced: Some((
                RECONCILIATION_PAUSED_REASON.to_string(),
                "The cluster reconciliation is paused. The cluster spec is not applied."
                    .to_string(),
            )),
        }
    }

    /// Creates the builder for a reconciliation which failed with the given error.
    ///
    /// The reason and the message of the condition are the same as in the Kubernetes Event which
    /// is published for the error.
    pub fn not_synced(error: &impl ReconcilerError) -> Self {
        Self {
            not_synced: Some((error.category().to_string(), error_message(error))),
        }
    }

    fn synced_condition(&self) -> ClusterCondition {
        match &self.not_synced {
            None => ClusterCondition {
                reason: None,
                message: Some("The cluster spec was reconciled.".to_string()),
                status: ClusterConditionStatus::True,
                type_: ClusterConditionType::Synced,
                last_transition_time: None,
            },
            Some((reason, message)) => ClusterCondition {
                reason: Some(reason.clone()),
                message: Some(message.clone()),
                status: ClusterConditionStatus::False,
                type_: ClusterConditionType::Synced,
                last_transition_time: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use snafu::Snafu;
    use strum::{EnumDiscriminants, IntoStaticStr};

    use super::*;

    #[derive(Debug, EnumDiscriminants, Snafu)]
    #[strum_discriminants(derive(IntoStaticStr))]
    enum Error {
        #[snafu(display("failed to dereference resources"))]
        Dereference {
            source: MissingAuthenticationClassError,
        },
    }

    #[derive(Debug, Snafu)]
    #[snafu(display("AuthenticationClass missing not found"))]
    struct MissingAuthenticationClassError;

    impl ReconcilerError for Error {
        fn category(&self) -> &'static str {
            ErrorDiscriminants::from(self).into()
        }
    }

    #[test]
    fn successful_reconciliation_is_synced() {
        assert_eq!(
            ClusterCondition {
                reason: None,
                message: Some("The cluster spec was reconciled.".to_string()),
                status: ClusterConditionStatus::True,
                type_: ClusterConditionType::Synced,
                last_transition_time: None,
            },
            ReconcileConditionBuilder::synced().synced_condition()
        );
    }

    #[test]
    fn paused_reconciliation_is_not_synced() {
        assert_eq!(
            ClusterCondition {
                reason: Some("ReconciliationPaused".to_string()),
                message: Some(
                    "The cluster reconciliation is paused. The cluster spec is not applied."
                        .to_string()
                ),
                status: ClusterConditionStatus::False,
                type_: ClusterConditionType::Synced,
                last_transition_time: None,
            },
            ReconcileConditionBuilder::reconciliation_paused().synced_condition()
        );
    }

    #[test]
    fn only_a_synced_or_a_paused_reconciliation_is_good() {
        let error = Error::Dereference {
            source: MissingAuthenticationClassError,
        };

        assert!(
            ReconcileConditionBuilder::synced()
                .synced_condition()
                .is_good()
        );
        assert!(
            ReconcileConditionBuilder::reconciliation_paused()
                .synced_condition()
                .is_good()
        );
        assert!(
            !ReconcileConditionBuilder::not_synced(&error)
                .synced_condition()
                .is_good()
        );
    }

    #[test]
    fn failed_reconciliation_is_not_synced_with_the_error_as_reason_and_message() {
        let error = Error::Dereference {
            source: MissingAuthenticationClassError,
        };

        assert_eq!(
            ClusterCondition {
                reason: Some("Dereference".to_string()),
                message: Some(
                    "failed to dereference resources: AuthenticationClass missing not found"
                        .to_string()
                ),
                status: ClusterConditionStatus::False,
                type_: ClusterConditionType::Synced,
                last_transition_time: None,
            },
            ReconcileConditionBuilder::not_synced(&error).synced_condition()
        );
    }
}
