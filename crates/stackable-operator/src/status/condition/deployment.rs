use std::cmp;

use k8s_openapi::api::apps::v1::Deployment;
use kube::ResourceExt;

use crate::status::condition::{
    ClusterCondition, ClusterConditionSet, ClusterConditionStatus, ClusterConditionType,
    ConditionBuilder,
};

/// Default implementation to build [`ClusterCondition`]s for
/// `Deployment` resources.
///
/// Currently only the `ClusterConditionType::Available` is implemented. This will be extended
/// to support all `ClusterConditionType`s in the future.
pub struct DeploymentConditionBuilder {
    deployments: Vec<Deployment>,

    /// `None` means that no condition is built if there are no Deployments.
    availability_if_empty: Option<ClusterConditionStatus>,
}

impl Default for DeploymentConditionBuilder {
    fn default() -> Self {
        Self {
            deployments: Vec::new(),
            availability_if_empty: Some(ClusterConditionStatus::True),
        }
    }
}

impl ConditionBuilder for DeploymentConditionBuilder {
    fn build_conditions(&self) -> ClusterConditionSet {
        if self.deployments.is_empty() && self.availability_if_empty.is_none() {
            ClusterConditionSet::new()
        } else {
            vec![self.available()].into()
        }
    }
}

impl DeploymentConditionBuilder {
    /// Creates the builder for a cluster which can be available without Deployments. No condition
    /// is built if there are none.
    ///
    /// `None` means that the Deployments could not be determined, so the availability is unknown.
    pub fn from_deployments(deployments: Option<Vec<Deployment>>) -> Self {
        match deployments {
            Some(deployments) => Self {
                deployments,
                availability_if_empty: None,
            },
            None => Self {
                deployments: Vec::new(),
                availability_if_empty: Some(ClusterConditionStatus::Unknown),
            },
        }
    }

    pub fn add(&mut self, deployment: Deployment) {
        self.deployments.push(deployment);
    }

    fn available(&self) -> ClusterCondition {
        let mut available = match &self.availability_if_empty {
            Some(availability) if self.deployments.is_empty() => availability.clone(),
            _ => ClusterConditionStatus::True,
        };
        let mut unavailable_resources = vec![];
        for deployment in &self.deployments {
            let current_status = Self::deployment_available(deployment);

            if current_status != ClusterConditionStatus::True {
                unavailable_resources.push(deployment.name_any());
            }

            available = cmp::max(available, current_status);
        }

        // We need to sort here to make sure roles and role groups are not changing position
        // due to the HashMap (random order) logic.
        unavailable_resources.sort();

        let message = match available {
            ClusterConditionStatus::True => {
                "All Deployments have the requested amount of ready replicas.".to_string()
            }
            ClusterConditionStatus::False => {
                format!("Deployment {unavailable_resources:?} missing ready replicas.")
            }
            ClusterConditionStatus::Unknown => {
                "Deployment status cannot be determined.".to_string()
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
    fn deployment_available(deployment: &Deployment) -> ClusterConditionStatus {
        let requested_replicas = deployment
            .spec
            .as_ref()
            .and_then(|spec| spec.replicas)
            .unwrap_or_default();
        let available_replicas = deployment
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
    use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStatus};

    use crate::status::condition::{
        ClusterCondition, ClusterConditionStatus, ClusterConditionType, ConditionBuilder,
        deployment::DeploymentConditionBuilder,
    };

    fn build_deployment(spec_replicas: i32, available_replicas: i32) -> Deployment {
        Deployment {
            spec: Some(DeploymentSpec {
                replicas: Some(spec_replicas),
                ..DeploymentSpec::default()
            }),
            status: Some(DeploymentStatus {
                available_replicas: Some(available_replicas),
                ..DeploymentStatus::default()
            }),
            ..Deployment::default()
        }
    }

    #[test]
    fn available() {
        let deployment = build_deployment(3, 3);

        assert_eq!(
            DeploymentConditionBuilder::deployment_available(&deployment),
            ClusterConditionStatus::True
        );
    }

    #[test]
    fn unavailable() {
        let deployment = build_deployment(3, 2);

        assert_eq!(
            DeploymentConditionBuilder::deployment_available(&deployment),
            ClusterConditionStatus::False
        );

        let deployment = build_deployment(3, 4);

        assert_eq!(
            DeploymentConditionBuilder::deployment_available(&deployment),
            ClusterConditionStatus::False
        );
    }

    #[test]
    fn condition_available() {
        let mut deployment_condition_builder = DeploymentConditionBuilder::default();
        deployment_condition_builder.add(build_deployment(3, 3));

        let conditions = deployment_condition_builder.build_conditions();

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
        let mut deployment_condition_builder = DeploymentConditionBuilder::default();
        deployment_condition_builder.add(build_deployment(3, 2));

        let conditions = deployment_condition_builder.build_conditions();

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

    #[test]
    fn condition_from_listed_resources() {
        let unknown = DeploymentConditionBuilder::from_deployments(None);
        let none = DeploymentConditionBuilder::from_deployments(Some(vec![]));
        let available =
            DeploymentConditionBuilder::from_deployments(Some(vec![build_deployment(3, 3)]));

        let availability = |condition_builder: &DeploymentConditionBuilder| {
            Vec::<ClusterCondition>::from(condition_builder.build_conditions())
                .into_iter()
                .map(|condition| (condition.type_, condition.status))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            vec![(
                ClusterConditionType::Available,
                ClusterConditionStatus::Unknown
            )],
            availability(&unknown)
        );
        assert_eq!(
            Vec::<(ClusterConditionType, ClusterConditionStatus)>::new(),
            availability(&none)
        );
        assert_eq!(
            vec![(
                ClusterConditionType::Available,
                ClusterConditionStatus::True
            )],
            availability(&available)
        );
    }
}
