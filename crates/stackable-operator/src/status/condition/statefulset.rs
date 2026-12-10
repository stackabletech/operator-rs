use std::cmp;

use k8s_openapi::api::apps::v1::StatefulSet;
use kube::ResourceExt;

use crate::status::condition::{
    ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
    ConditionBuilder,
};

/// Default implementation to build [`ClusterCondition`]s for
/// `StatefulSet` resources.
///
/// Currently only the `ClusterConditionType::Available` is implemented. This will be extended
/// to support all `ClusterConditionType`s in the future.
#[derive(Default)]
pub struct StatefulSetConditionBuilder {
    stateful_sets: Vec<StatefulSet>,
    availability_if_empty: ClusterConditionStatus,
}

impl ConditionBuilder for StatefulSetConditionBuilder {
    fn build_conditions(&self) -> ClusterConditionSet {
        vec![self.available()].into()
    }
}

impl StatefulSetConditionBuilder {
    /// Sets the availability which is reported if no StatefulSets are added.
    ///
    /// Defaults to available, so that the builder can be combined with the builders of other
    /// workloads.
    pub fn set_availability_if_empty(&mut self, availability: ClusterConditionStatus) {
        self.availability_if_empty = availability;
    }

    pub fn add(&mut self, sts: StatefulSet) {
        self.stateful_sets.push(sts);
    }

    fn available(&self) -> ClusterCondition {
        let mut available = if self.stateful_sets.is_empty() {
            self.availability_if_empty.clone()
        } else {
            ClusterConditionStatus::True
        };
        let mut unavailable_resources = vec![];
        for sts in &self.stateful_sets {
            let current_status = Self::stateful_set_available(sts);

            if current_status != ClusterConditionStatus::True {
                unavailable_resources.push(sts.name_any());
            }

            available = cmp::max(available, current_status);
        }

        // We need to sort here to make sure roles and role groups are not changing position
        // due to the HashMap (random order) logic.
        unavailable_resources.sort();

        let message = match available {
            ClusterConditionStatus::True => {
                "All StatefulSet have the requested amount of ready replicas.".to_string()
            }
            ClusterConditionStatus::False if self.stateful_sets.is_empty() => {
                "No StatefulSet found.".to_string()
            }
            ClusterConditionStatus::False => {
                format!("StatefulSet {unavailable_resources:?} missing ready replicas.")
            }
            ClusterConditionStatus::Unknown => {
                "StatefulSet status cannot be determined.".to_string()
            }
        };

        ClusterCondition {
            reason: None,
            message: Some(message),
            status: available,
            type_: ClusterConditionType::Available,
            last_transition_time: None,
        }
    }

    /// Returns a condition "Available: True" if the number of requested replicas matches
    /// the number of available replicas. In addition, there needs to be at least one replica
    /// available.
    fn stateful_set_available(sts: &StatefulSet) -> ClusterConditionStatus {
        let requested_replicas = sts
            .spec
            .as_ref()
            .and_then(|spec| spec.replicas)
            .unwrap_or_default();
        let available_replicas = sts
            .status
            .as_ref()
            .and_then(|status| status.available_replicas)
            .unwrap_or_default();

        if requested_replicas == available_replicas && requested_replicas != 0 {
            ClusterConditionStatus::True
        } else {
            ClusterConditionStatus::False
        }
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::api::apps::v1::{StatefulSet, StatefulSetSpec, StatefulSetStatus};
    use rstest::rstest;

    use crate::status::condition::{
        ClusterCondition, ClusterConditionStatus, ClusterConditionType, ConditionBuilder,
        statefulset::StatefulSetConditionBuilder,
    };

    fn build_sts(spec_replicas: i32, available_replicas: i32) -> StatefulSet {
        StatefulSet {
            spec: Some(StatefulSetSpec {
                replicas: Some(spec_replicas),
                ..StatefulSetSpec::default()
            }),
            status: Some(StatefulSetStatus {
                available_replicas: Some(available_replicas),
                ..StatefulSetStatus::default()
            }),
            ..StatefulSet::default()
        }
    }

    #[test]
    fn available() {
        let sts = build_sts(3, 3);

        assert_eq!(
            StatefulSetConditionBuilder::stateful_set_available(&sts),
            ClusterConditionStatus::True
        );
    }

    #[test]
    fn unavailable() {
        let sts = build_sts(3, 2);

        assert_eq!(
            StatefulSetConditionBuilder::stateful_set_available(&sts),
            ClusterConditionStatus::False
        );

        let sts = build_sts(3, 4);

        assert_eq!(
            StatefulSetConditionBuilder::stateful_set_available(&sts),
            ClusterConditionStatus::False
        );
    }

    #[rstest]
    #[case::default(
        None,
        ClusterConditionStatus::True,
        "All StatefulSet have the requested amount of ready replicas."
    )]
    #[case::not_available(
        Some(ClusterConditionStatus::False),
        ClusterConditionStatus::False,
        "No StatefulSet found."
    )]
    #[case::unknown(
        Some(ClusterConditionStatus::Unknown),
        ClusterConditionStatus::Unknown,
        "StatefulSet status cannot be determined."
    )]
    fn condition_without_stateful_sets(
        #[case] availability_if_empty: Option<ClusterConditionStatus>,
        #[case] expected_status: ClusterConditionStatus,
        #[case] expected_message: &str,
    ) {
        let mut sts_condition_builder = StatefulSetConditionBuilder::default();
        if let Some(availability) = availability_if_empty {
            sts_condition_builder.set_availability_if_empty(availability);
        }

        let condition = sts_condition_builder.available();

        assert_eq!(expected_status, condition.status);
        assert_eq!(Some(expected_message), condition.message.as_deref());
    }

    #[test]
    fn availability_if_empty_is_ignored_with_stateful_sets() {
        let mut sts_condition_builder = StatefulSetConditionBuilder::default();
        sts_condition_builder.set_availability_if_empty(ClusterConditionStatus::False);
        sts_condition_builder.add(build_sts(3, 3));

        assert_eq!(
            ClusterConditionStatus::True,
            sts_condition_builder.available().status
        );
    }

    #[test]
    fn condition_available() {
        let mut sts_condition_builder = StatefulSetConditionBuilder::default();
        sts_condition_builder.add(build_sts(3, 3));

        let conditions = sts_condition_builder.build_conditions();

        let got = conditions
            .conditions
            .get::<usize>(ClusterConditionType::Available.into())
            .cloned()
            .unwrap()
            .unwrap();

        let expected = ClusterCondition {
            type_: ClusterConditionType::Available,
            status: ClusterConditionStatus::True,
            ..ClusterCondition::default()
        };

        assert_eq!(got.type_, expected.type_);
        assert_eq!(got.status, expected.status);
    }

    #[test]
    fn condition_unavailable() {
        let mut sts_condition_builder = StatefulSetConditionBuilder::default();
        sts_condition_builder.add(build_sts(3, 2));

        let conditions = sts_condition_builder.build_conditions();

        let got = conditions
            .conditions
            .get::<usize>(ClusterConditionType::Available.into())
            .cloned()
            .unwrap()
            .unwrap();

        let expected = ClusterCondition {
            type_: ClusterConditionType::Available,
            status: ClusterConditionStatus::False,
            ..ClusterCondition::default()
        };

        assert_eq!(got.type_, expected.type_);
        assert_eq!(got.status, expected.status);
    }
}
