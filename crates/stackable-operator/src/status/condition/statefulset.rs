use std::cmp;

use k8s_openapi::api::apps::v1::StatefulSet;
use kube::ResourceExt;

use crate::status::condition::{
    ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
    ConditionBuilder,
};

/// Default implementation to build [`ClusterCondition`]s for `StatefulSet` resources.
///
/// Currently only the `ClusterConditionType::Available` is implemented.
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
    /// Creates the builder for a cluster which always has StatefulSets and is not available when
    /// there are none.
    ///
    /// `None` means that the StatefulSets could not be determined, so the availability is unknown.
    ///
    /// Use [`StatefulSetConditionBuilder::default`] if the cluster can be available without
    /// StatefulSets.
    pub fn from_stateful_sets(stateful_sets: Option<Vec<StatefulSet>>) -> Self {
        match stateful_sets {
            Some(stateful_sets) => Self {
                stateful_sets,
                availability_if_empty: ClusterConditionStatus::False,
            },
            None => Self {
                stateful_sets: Vec::new(),
                availability_if_empty: ClusterConditionStatus::Unknown,
            },
        }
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
    #[case::part_of_the_cluster(
        StatefulSetConditionBuilder::default(),
        ClusterConditionStatus::True,
        "All StatefulSet have the requested amount of ready replicas."
    )]
    #[case::required(
        StatefulSetConditionBuilder::from_stateful_sets(Some(vec![])),
        ClusterConditionStatus::False,
        "No StatefulSet found."
    )]
    #[case::unknown(
        StatefulSetConditionBuilder::from_stateful_sets(None),
        ClusterConditionStatus::Unknown,
        "StatefulSet status cannot be determined."
    )]
    fn condition_without_stateful_sets(
        #[case] sts_condition_builder: StatefulSetConditionBuilder,
        #[case] expected_status: ClusterConditionStatus,
        #[case] expected_message: &str,
    ) {
        let condition = sts_condition_builder.available();

        assert_eq!(expected_status, condition.status);
        assert_eq!(Some(expected_message), condition.message.as_deref());
    }

    #[rstest]
    #[case::unknown(None, ClusterConditionStatus::Unknown)]
    #[case::no_stateful_sets(Some(vec![]), ClusterConditionStatus::False)]
    #[case::available(Some(vec![build_sts(3, 3)]), ClusterConditionStatus::True)]
    #[case::replicas_missing(Some(vec![build_sts(3, 2)]), ClusterConditionStatus::False)]
    fn condition_from_stateful_sets(
        #[case] stateful_sets: Option<Vec<StatefulSet>>,
        #[case] expected_status: ClusterConditionStatus,
    ) {
        let sts_condition_builder = StatefulSetConditionBuilder::from_stateful_sets(stateful_sets);

        assert_eq!(expected_status, sts_condition_builder.available().status);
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
