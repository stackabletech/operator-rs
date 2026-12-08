use std::cmp;

use k8s_openapi::api::apps::v1::DaemonSet;
use kube::ResourceExt;

use crate::status::condition::{
    ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
    ConditionBuilder,
};

/// Default implementation to build [`ClusterCondition`]s for
/// `DaemonSet` resources.
///
/// Currently only the `ClusterConditionType::Available` is implemented. This will be extended
/// to support all `ClusterConditionType`s in the future.
#[derive(Default)]
pub struct DaemonSetConditionBuilder {
    daemon_sets: Vec<DaemonSet>,
    availability_if_empty: ClusterConditionStatus,
}

impl ConditionBuilder for DaemonSetConditionBuilder {
    fn build_conditions(&self) -> ClusterConditionSet {
        vec![self.available()].into()
    }
}

impl DaemonSetConditionBuilder {
    /// Sets the availability which is reported if no DaemonSets are added.
    ///
    /// Defaults to available, so that the builder can be combined with the builders of other
    /// workloads.
    pub fn set_availability_if_empty(&mut self, availability: ClusterConditionStatus) {
        self.availability_if_empty = availability;
    }

    pub fn add(&mut self, ds: DaemonSet) {
        self.daemon_sets.push(ds);
    }

    fn available(&self) -> ClusterCondition {
        let mut available = if self.daemon_sets.is_empty() {
            self.availability_if_empty.clone()
        } else {
            ClusterConditionStatus::True
        };
        let mut unavailable_resources = vec![];

        for ds in &self.daemon_sets {
            let current_status = Self::daemon_set_available(ds);

            if current_status != ClusterConditionStatus::True {
                unavailable_resources.push(ds.name_any());
            }

            available = cmp::max(available, current_status);
        }

        // We need to sort here to make sure roles and role groups are not changing position
        // due to the HashMap (random order) logic.
        unavailable_resources.sort();

        let message = match available {
            ClusterConditionStatus::True => {
                "All DaemonSet have the requested amount of ready replicas.".to_string()
            }
            ClusterConditionStatus::False if self.daemon_sets.is_empty() => {
                "No DaemonSet found.".to_string()
            }
            ClusterConditionStatus::False => {
                format!("DaemonSet {unavailable_resources:?} missing ready replicas.")
            }
            ClusterConditionStatus::Unknown => "DaemonSet status cannot be determined.".to_string(),
        };

        ClusterCondition {
            reason: None,
            message: Some(message),
            status: available,
            type_: ClusterConditionType::Available,
            last_transition_time: None,
        }
    }

    /// Returns a condition "Available: True" if the number of ready Pods is greater than zero.
    /// This is an heuristic that doesn't take into consideration if *all* eligible nodes have
    /// running Pods.
    /// Other fields of the daemon set status have been considered and discarded for being even less
    /// reliable/informative.
    fn daemon_set_available(ds: &DaemonSet) -> ClusterConditionStatus {
        let number_ready = ds
            .status
            .as_ref()
            .map(|status| status.number_ready)
            .unwrap_or_default();

        if number_ready > 0 {
            ClusterConditionStatus::True
        } else {
            ClusterConditionStatus::False
        }
    }
}

#[cfg(test)]
mod tests {
    use k8s_openapi::api::apps::v1::{DaemonSet, DaemonSetStatus};
    use rstest::rstest;

    use crate::status::condition::{
        ClusterCondition, ClusterConditionStatus, ClusterConditionType, ConditionBuilder,
        daemonset::DaemonSetConditionBuilder,
    };

    fn build_ds(number_ready: i32) -> DaemonSet {
        DaemonSet {
            status: Some(DaemonSetStatus {
                number_ready,
                ..DaemonSetStatus::default()
            }),
            ..DaemonSet::default()
        }
    }

    #[test]
    fn daemon_set_available() {
        let ds = build_ds(1);

        assert_eq!(
            DaemonSetConditionBuilder::daemon_set_available(&ds),
            ClusterConditionStatus::True
        );
    }

    #[test]
    fn daemon_set_unavailable() {
        let ds = build_ds(0);
        assert_eq!(
            DaemonSetConditionBuilder::daemon_set_available(&ds),
            ClusterConditionStatus::False
        );
    }

    #[rstest]
    #[case::default(
        None,
        ClusterConditionStatus::True,
        "All DaemonSet have the requested amount of ready replicas."
    )]
    #[case::not_available(
        Some(ClusterConditionStatus::False),
        ClusterConditionStatus::False,
        "No DaemonSet found."
    )]
    #[case::unknown(
        Some(ClusterConditionStatus::Unknown),
        ClusterConditionStatus::Unknown,
        "DaemonSet status cannot be determined."
    )]
    fn condition_without_daemon_sets(
        #[case] availability_if_empty: Option<ClusterConditionStatus>,
        #[case] expected_status: ClusterConditionStatus,
        #[case] expected_message: &str,
    ) {
        let mut ds_condition_builder = DaemonSetConditionBuilder::default();
        if let Some(availability) = availability_if_empty {
            ds_condition_builder.set_availability_if_empty(availability);
        }

        let condition = ds_condition_builder.available();

        assert_eq!(expected_status, condition.status);
        assert_eq!(Some(expected_message), condition.message.as_deref());
    }

    #[test]
    fn availability_if_empty_is_ignored_with_daemon_sets() {
        let mut ds_condition_builder = DaemonSetConditionBuilder::default();
        ds_condition_builder.set_availability_if_empty(ClusterConditionStatus::False);
        ds_condition_builder.add(build_ds(1));

        assert_eq!(
            ClusterConditionStatus::True,
            ds_condition_builder.available().status
        );
    }

    #[test]
    fn daemon_set_condition_available() {
        let mut ds_condition_builder = DaemonSetConditionBuilder::default();
        ds_condition_builder.add(build_ds(1));

        let conditions = ds_condition_builder.build_conditions();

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
    fn daemon_set_condition_unavailable() {
        let mut ds_condition_builder = DaemonSetConditionBuilder::default();
        ds_condition_builder.add(build_ds(0));

        let conditions = ds_condition_builder.build_conditions();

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
