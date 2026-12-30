//! A structure containing the cluster resources.

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Debug,
};

#[cfg(doc)]
use k8s_openapi::api::core::v1::{NodeSelector, Pod};
use k8s_openapi::{
    DeepMerge, NamespaceResourceScope,
    api::{
        apps::v1::{
            DaemonSet, DaemonSetSpec, Deployment, DeploymentSpec, StatefulSet, StatefulSetSpec,
        },
        batch::v1::Job,
        core::v1::{
            ConfigMap, ObjectReference, PodSpec, PodTemplateSpec, Secret, Service, ServiceAccount,
        },
        networking::v1::NetworkPolicy,
        policy::v1::PodDisruptionBudget,
        rbac::v1::RoleBinding,
    },
    apimachinery::pkg::apis::meta::v1::{LabelSelector, LabelSelectorRequirement},
};
use kube::{Resource, ResourceExt};
use serde::{Serialize, de::DeserializeOwned};
use snafu::{OptionExt, ResultExt, Snafu};
use tracing::{debug, info, warn};

use crate::{
    client::{Client, GetApi},
    commons::{
        cluster_operation::ClusterOperation,
        resources::{
            ComputeResource, LIMIT_REQUEST_RATIO_CPU, LIMIT_REQUEST_RATIO_MEMORY,
            ResourceRequirementsExt, ResourceRequirementsType,
        },
    },
    deep_merger::{self, ObjectOverrides},
    kvp::{
        Label, LabelError, Labels,
        consts::{K8S_APP_INSTANCE_KEY, K8S_APP_MANAGED_BY_KEY, K8S_APP_NAME_KEY},
    },
    utils::format_full_controller_name,
};

type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, Snafu)]
pub enum Error {
    #[snafu(display("object is missing key {key:?}"))]
    MissingObjectKey { key: &'static str },

    #[snafu(display("failed to list cluster resources with label selector"))]
    ListClusterResources {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
    },

    #[snafu(display("label {label:?} is missing"))]
    MissingLabel { label: &'static str },

    #[snafu(display(
        "label {label:?} contains unexpected values - expected {expected_content:?}, got {actual_content:?}"
    ))]
    UnexpectedLabelContent {
        label: &'static str,
        expected_content: String,
        actual_content: String,
    },

    #[snafu(display("failed to get resource"))]
    GetResource {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
    },

    #[snafu(display("failed to apply patch"))]
    ApplyPatch {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
    },

    #[snafu(display("failed to delete orphaned resource"))]
    DeleteOrphanedResource {
        #[snafu(source(from(crate::client::Error, Box::new)))]
        source: Box<crate::client::Error>,
    },

    #[snafu(display("failed to apply user-provided object overrides"))]
    ApplyObjectOverrides { source: deep_merger::Error },
}

/// A cluster resource handled by [`ClusterResources`].
///
/// This trait is used in the function signatures of [`ClusterResources`] and restricts the
/// possible kinds of resources. [`ClusterResources::delete_orphaned_resources`] iterates over all
/// implementations and removes the orphaned resources. Therefore if a new implementation is added,
/// it must be added to [`ClusterResources::delete_orphaned_resources`] as well.
pub trait ClusterResource:
    Clone
    + DeepMerge
    + Debug
    + DeserializeOwned
    + Resource<DynamicType = (), Scope = NamespaceResourceScope>
    + GetApi<Namespace = str>
    + Serialize
{
    /// This must be implemented for any [`ClusterResources`] that should be adapted before
    /// applying depending on the chosen [`ClusterResourceApplyStrategy`].
    /// An example would be setting [`StatefulSet`] replicas to 0 for the
    /// `ClusterResourceApplyStrategy::ClusterStopped`.
    fn maybe_mutate(self, _strategy: &ClusterResourceApplyStrategy) -> Self {
        self
    }

    fn pod_spec(&self) -> Option<&PodSpec> {
        None
    }
}

/// The [`ClusterResourceApplyStrategy`] defines how to handle resources applied by the operators.
/// This can be default behavior (apply_patch), only retrieving resources (get) for cluster status
/// purposes or doing nothing.
#[derive(Debug, Eq, PartialEq, strum::Display)]
pub enum ClusterResourceApplyStrategy {
    /// Default strategy. Resources a applied via the [`Client::apply_patch`] client method.
    Default,
    /// Strategy to pause reconciliation. This means any cluster changes (e.g. in the custom resource
    /// spec) are ignored. Resources are not applied at all but merely fetched via the
    /// [`Client::get_opt`] method in order to still be able to e.g. update the cluster status.
    /// Resources which are not deployed, because reconciliation was already paused when the
    /// cluster was created, are passed through as built.
    ReconciliationPaused,
    /// Strategy to stop the cluster. This means no Pods should be scheduled for either [`StatefulSet`],
    /// [`DaemonSet`] or [`Deployment`]. This is done by setting the [`StatefulSet`] or [`Deployment`]
    /// replicas to 0. For [`DaemonSet`] this is done via an unreachable [`NodeSelector`].
    ///
    /// Resources are applied via the [`Client::apply_patch`] client method.
    ClusterStopped,
    /// Dry-run strategy that doesn't actually create any workload resources. This is useful for
    /// Superset and Airflow clusters that need to wait for their databases to be set up first.
    NoApply,
}

impl From<&ClusterOperation> for ClusterResourceApplyStrategy {
    fn from(commons_spec: &ClusterOperation) -> Self {
        if commons_spec.reconciliation_paused {
            Self::ReconciliationPaused
        } else if commons_spec.stopped {
            Self::ClusterStopped
        } else {
            Self::Default
        }
    }
}

impl ClusterResourceApplyStrategy {
    /// Interacts with the API server depending on the strategy.
    /// This can be applying, listing resources or doing nothing.
    async fn run<T: ClusterResource + Sync>(
        &self,
        manager: &str,
        resource: &T,
        client: &Client,
    ) -> Result<T> {
        match self {
            Self::ReconciliationPaused => {
                if let Some(deployed) = client
                    .get_opt(
                        &resource.name_any(),
                        resource
                            .namespace()
                            .as_deref()
                            .context(MissingObjectKeySnafu { key: "namespace" })?,
                    )
                    .await
                    .context(GetResourceSnafu)?
                {
                    debug!(
                        "Fetched resource [{kind}/{name}] to derive the cluster status, instead \
                        of applying it because of [{strategy}] strategy; it is deployed.",
                        kind = T::kind(&()),
                        name = resource.name_any(),
                        strategy = self
                    );
                    Ok(deployed)
                } else {
                    // Nothing is deployed yet if reconciliation was already paused when the
                    // cluster was created. Failing here instead would requeue the reconciliation
                    // forever, as nothing changes in between.
                    debug!(
                        "Fetched resource [{kind}/{name}] to derive the cluster status, instead \
                        of applying it because of [{strategy}] strategy; it is not deployed, so \
                        the built one is passed through.",
                        kind = T::kind(&()),
                        name = resource.name_any(),
                        strategy = self
                    );
                    Ok(resource.clone())
                }
            }
            Self::Default | Self::ClusterStopped => {
                debug!(
                    "Patching resource [{}] because of [{}] strategy.",
                    resource.name_any(),
                    self
                );
                client
                    .apply_patch(manager, resource, resource)
                    .await
                    .context(ApplyPatchSnafu)
            }
            Self::NoApply => {
                debug!(
                    "Skip creating resource [{}] because of [{}] strategy.",
                    resource.name_any(),
                    self
                );
                Ok(resource.clone())
            }
        }
    }

    /// Indicates if orphaned resources should be deleted depending on the strategy.
    const fn delete_orphans(&self) -> bool {
        match self {
            Self::NoApply | Self::ReconciliationPaused => false,
            Self::ClusterStopped | Self::Default => true,
        }
    }
}

// IMPORTANT: Don't forget to add new Resources to [`delete_orphaned_resources`] as well!
impl ClusterResource for ConfigMap {}
impl ClusterResource for Secret {}
impl ClusterResource for Service {}
impl ClusterResource for ServiceAccount {}
impl ClusterResource for RoleBinding {}
impl ClusterResource for PodDisruptionBudget {}
impl ClusterResource for NetworkPolicy {}
#[cfg(feature = "crds")]
impl ClusterResource for crate::crd::listener::v1alpha1::Listener {}

impl ClusterResource for Job {
    fn pod_spec(&self) -> Option<&PodSpec> {
        self.spec
            .as_ref()
            .and_then(|spec| spec.template.spec.as_ref())
    }
}

impl ClusterResource for StatefulSet {
    fn maybe_mutate(self, strategy: &ClusterResourceApplyStrategy) -> Self {
        match strategy {
            ClusterResourceApplyStrategy::ClusterStopped => Self {
                spec: Some(StatefulSetSpec {
                    replicas: Some(0),
                    ..self.spec.unwrap_or_default()
                }),
                ..self
            },
            ClusterResourceApplyStrategy::Default
            | ClusterResourceApplyStrategy::ReconciliationPaused
            | ClusterResourceApplyStrategy::NoApply => self,
        }
    }

    fn pod_spec(&self) -> Option<&PodSpec> {
        self.spec
            .as_ref()
            .and_then(|spec| spec.template.spec.as_ref())
    }
}

impl ClusterResource for DaemonSet {
    fn maybe_mutate(self, strategy: &ClusterResourceApplyStrategy) -> Self {
        match strategy {
            ClusterResourceApplyStrategy::ClusterStopped => Self {
                spec: Some(DaemonSetSpec {
                    template: PodTemplateSpec {
                        spec: Some(PodSpec {
                            node_selector: Some(BTreeMap::from([(
                                "stackable.tech/do-not-schedule".to_string(),
                                "cluster-stopped".to_string(),
                            )])),
                            ..self
                                .spec
                                .clone()
                                .unwrap_or_default()
                                .template
                                .spec
                                .unwrap_or_default()
                        }),
                        ..self.spec.clone().unwrap_or_default().template
                    },
                    ..self.spec.unwrap_or_default()
                }),
                ..self
            },
            ClusterResourceApplyStrategy::Default
            | ClusterResourceApplyStrategy::ReconciliationPaused
            | ClusterResourceApplyStrategy::NoApply => self,
        }
    }

    fn pod_spec(&self) -> Option<&PodSpec> {
        self.spec
            .as_ref()
            .and_then(|spec| spec.template.spec.as_ref())
    }
}

impl ClusterResource for Deployment {
    fn maybe_mutate(self, strategy: &ClusterResourceApplyStrategy) -> Self {
        match strategy {
            ClusterResourceApplyStrategy::ClusterStopped => Self {
                spec: Some(DeploymentSpec {
                    replicas: Some(0),
                    ..self.spec.unwrap_or_default()
                }),
                ..self
            },
            ClusterResourceApplyStrategy::Default
            | ClusterResourceApplyStrategy::ReconciliationPaused
            | ClusterResourceApplyStrategy::NoApply => self,
        }
    }

    fn pod_spec(&self) -> Option<&PodSpec> {
        self.spec
            .as_ref()
            .and_then(|spec| spec.template.spec.as_ref())
    }
}

/// A structure containing the cluster resources.
///
/// Cluster resources can be added and orphaned resources are deleted. A cluster resource becomes
/// orphaned for instance if a role or role group is removed from a cluster specification.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use k8s_openapi::api::{
///     apps::v1::StatefulSet,
///     core::v1::{ConfigMap, Service},
/// };
/// use kube::{
///     CustomResource,
///     core::{CustomResourceExt, Resource},
///     runtime::controller::Action,
/// };
/// use schemars::JsonSchema;
/// use serde::{Deserialize, Serialize};
/// use stackable_operator::{
///     client::Client,
///     cluster_resources::{self, ClusterResourceApplyStrategy, ClusterResources},
///     deep_merger::ObjectOverrides,
///     role_utils::Role,
/// };
///
/// const APP_NAME: &str = "app";
/// const OPERATOR_NAME: &str = "app.stackable.tech";
/// const CONTROLLER_NAME: &str = "appcluster";
///
/// #[derive(Clone, CustomResource, Debug, Deserialize, JsonSchema, Serialize)]
/// #[kube(
///     group = "app.stackable.tech",
///     version = "v1",
///     kind = "AppCluster",
///     plural = "AppClusters",
///     namespaced
/// )]
/// struct AppClusterSpec {
///     #[serde(default)]
///     pub object_overrides: ObjectOverrides,
/// }
///
/// enum Error {
///     CreateClusterResources { source: cluster_resources::Error },
///     AddClusterResource { source: cluster_resources::Error },
///     DeleteOrphanedClusterResources { source: cluster_resources::Error },
/// };
///
/// async fn reconcile(app: Arc<AppCluster>, client: Arc<Client>) -> Result<Action, Error> {
///     let mut cluster_resources = ClusterResources::new(
///         APP_NAME,
///         OPERATOR_NAME,
///         CONTROLLER_NAME,
///         &app.object_ref(&()),
///         ClusterResourceApplyStrategy::Default,
///         &app.spec.object_overrides,
///     )
///     .map_err(|source| Error::CreateClusterResources { source })?;
///
///     let role_service = Service::default();
///     let patched_role_service = cluster_resources
///         .add(&client, role_service)
///         .await
///         .map_err(|source| Error::AddClusterResource { source })?;
///
///     let rolegroup_service = Service::default();
///     cluster_resources
///         .add(&client, rolegroup_service)
///         .await
///         .map_err(|source| Error::AddClusterResource { source })?;
///
///     let rolegroup_configmap = ConfigMap::default();
///     cluster_resources
///         .add(&client, rolegroup_configmap)
///         .await
///         .map_err(|source| Error::AddClusterResource { source })?;
///
///     let rolegroup_statefulset = StatefulSet::default();
///     cluster_resources
///         .add(&client, rolegroup_statefulset)
///         .await
///         .map_err(|source| Error::AddClusterResource { source })?;
///
///     let discovery_configmap = ConfigMap::default();
///     let patched_discovery_configmap = cluster_resources
///         .add(&client, discovery_configmap)
///         .await
///         .map_err(|source| Error::AddClusterResource { source })?;
///
///     cluster_resources
///         .delete_orphaned_resources(&client)
///         .await
///         .map_err(|source| Error::DeleteOrphanedClusterResources { source })?;
///
///     Ok(Action::await_change())
/// }
/// ```
#[derive(Debug, PartialEq)]
pub struct ClusterResources<'a> {
    /// The namespace of the cluster
    namespace: String,

    /// The name of the cluster
    app_instance: String,

    /// The name of the application
    app_name: String,

    /// The uid of the cluster object
    cluster_uid: String,

    // TODO (Techassi): Add doc comments
    operator_name: String,

    // TODO (Techassi): Add doc comments
    controller_name: String,

    // TODO (Techassi): Add doc comment
    manager: String,

    /// The unique IDs of the cluster resources
    resource_ids: HashSet<String>,

    /// Strategy to manage how cluster resources are applied. Resources could be patched, merged
    /// or not applied at all depending on the strategy.
    apply_strategy: ClusterResourceApplyStrategy,

    /// Arbitrary Kubernetes object overrides specified by the user via the CRD.
    object_overrides: &'a ObjectOverrides,

    /// The indices of the object_overrides entries that matched at least one of
    /// the added resources.
    matched_object_overrides: HashSet<usize>,
}

impl<'a> ClusterResources<'a> {
    /// Constructs new `ClusterResources`.
    ///
    /// # Arguments
    ///
    /// * `app_name` - The lower-case application name used in the resource labels, e.g.
    ///   "zookeeper"
    /// * `operator_name` - The FQDN-style name of the operator, such as ""zookeeper.stackable.tech""
    /// * `controller_name` - The name of the lower-case name of the primary resource that
    ///   the controller manages, such as "zookeepercluster"
    /// * `cluster` - A reference to the cluster containing the name and namespace of the cluster
    /// * `apply_strategy` - A strategy to manage how cluster resources are applied to the API server
    ///
    /// The combination of (`operator_name`, `controller_name`) must be unique for each controller in the cluster,
    /// otherwise resources created by another controller are detected as orphaned and deleted.
    ///
    /// # Errors
    ///
    /// If `cluster` does not contain a namespace and a name then an [`Error::MissingObjectKey`] is
    /// returned.
    pub fn new(
        app_name: &str,
        operator_name: &str,
        controller_name: &str,
        cluster: &ObjectReference,
        apply_strategy: ClusterResourceApplyStrategy,
        object_overrides: &'a ObjectOverrides,
    ) -> Result<Self> {
        let namespace = cluster
            .namespace
            .clone()
            .context(MissingObjectKeySnafu { key: "namespace" })?;
        let app_instance = cluster
            .name
            .clone()
            .context(MissingObjectKeySnafu { key: "name" })?;
        let cluster_uid = cluster
            .uid
            .clone()
            .context(MissingObjectKeySnafu { key: "uid" })?;

        Ok(ClusterResources {
            namespace,
            app_instance,
            app_name: app_name.into(),
            cluster_uid,
            operator_name: operator_name.into(),
            controller_name: controller_name.into(),
            manager: format_full_controller_name(operator_name, controller_name),
            resource_ids: HashSet::default(),
            apply_strategy,
            object_overrides,
            matched_object_overrides: HashSet::default(),
        })
    }

    /// Return required labels for cluster resources to be uniquely identified for clean up.
    // TODO: This is a (quick-fix) helper method but should be replaced by better label handling
    pub fn get_required_labels(&self) -> Result<Labels, LabelError> {
        let mut labels = Labels::common(&self.app_name, &self.app_instance)?;

        labels.insert(Label::managed_by(
            &self.operator_name,
            &self.controller_name,
        )?);

        Ok(labels)
    }

    /// Adds a resource to the cluster resources.
    ///
    /// Which resource is returned depends on the [`ClusterResourceApplyStrategy`]: the strategies
    /// which apply resources return the patched one, and
    /// [`ClusterResourceApplyStrategy::ReconciliationPaused`] returns the deployed one. A resource
    /// which is neither applied nor deployed is returned as it would have been applied, which
    /// currently means with the object overrides of the user applied to it.
    ///
    /// A resource which was not applied lacks `metadata.uid` and `metadata.resourceVersion`, which
    /// the API server populates when it persists an object.
    ///
    /// Callers must not expect a `status` from the returned resource either, whether it was applied
    /// or not: a status is populated by the controller owning the resource, so a freshly applied
    /// resource has none yet, and the status of a deployed resource can lack the expected contents,
    /// e.g. a Listener which has not published its ingress addresses yet.
    ///
    /// # Arguments
    ///
    /// * `client` - The client which is used to access Kubernetes
    /// * `resource` - A resource to add to the cluster
    ///
    /// # Errors
    ///
    /// If the labels of the given resource are not set properly then an [`Error::MissingLabel`] or
    /// [`Error::UnexpectedLabelContent`] is returned. The expected labels are:
    ///
    /// * `app.kubernetes.io/instance = <cluster.name>`
    /// * `app.kubernetes.io/managed-by = <app_name>-operator`
    /// * `app.kubernetes.io/name = <app_name>`
    ///
    /// If orphaned resources are deleted according to the [`ClusterResourceApplyStrategy`] and
    /// the patched resource does not contain a UID then an [`Error::MissingObjectKey`] is
    /// returned.
    pub async fn add<T: ClusterResource + Sync>(
        &mut self,
        client: &Client,
        resource: T,
    ) -> Result<T> {
        Self::check_labels(
            resource.labels(),
            &[
                K8S_APP_INSTANCE_KEY,
                K8S_APP_MANAGED_BY_KEY,
                K8S_APP_NAME_KEY,
            ],
            &[&self.app_instance, &self.manager, &self.app_name],
        )?;

        if let Some(pod_spec) = resource.pod_spec() {
            pod_spec
                .check_resource_requirement(ResourceRequirementsType::Limits, "cpu")
                .unwrap_or_else(|err| warn!("{}", err));

            pod_spec
                .check_resource_requirement(ResourceRequirementsType::Limits, "memory")
                .unwrap_or_else(|err| warn!("{}", err));

            pod_spec
                .check_limit_to_request_ratio(&ComputeResource::Cpu, LIMIT_REQUEST_RATIO_CPU)
                .unwrap_or_else(|err| warn!("{}", err));

            pod_spec
                .check_limit_to_request_ratio(&ComputeResource::Memory, LIMIT_REQUEST_RATIO_MEMORY)
                .unwrap_or_else(|err| warn!("{}", err));
        }

        let mut mutated = resource.maybe_mutate(&self.apply_strategy);

        let matched_object_overrides = self
            .object_overrides
            .apply_to(&mut mutated)
            .context(ApplyObjectOverridesSnafu)?;
        self.matched_object_overrides
            .extend(matched_object_overrides);

        let patched_resource = self
            .apply_strategy
            .run(&self.manager, &mutated, client)
            .await?;

        // The resource IDs are solely used to tell apart orphaned resources from the ones added
        // in this reconciliation. Strategies which do not delete orphans do not apply resources
        // either, so the returned resource can lack a UID, namely if it was never deployed.
        if self.apply_strategy.delete_orphans() {
            let resource_id = patched_resource.uid().context(MissingObjectKeySnafu {
                key: "metadata/uid",
            })?;

            self.resource_ids.insert(resource_id);
        }

        Ok(patched_resource)
    }

    /// Checks that the given `labels` contain the given `expected_label` with
    /// the given `expected_content`.
    ///
    /// # Arguments
    ///
    /// * `labels` - The labels to check
    /// * `label` - The expected label
    /// * `expected_content` - The expected content of the label
    ///
    /// # Errors
    ///
    /// If `labels` does not contain `label` then an [`Error::MissingLabel`]
    /// is returned.
    ///
    /// If `labels` contains the given `label` but not with the
    /// `expected_content` then an [`Error::UnexpectedLabelContent`]
    /// is returned.
    fn check_label(
        labels: &BTreeMap<String, String>,
        expected_label: &'static str,
        expected_content: &str,
    ) -> Result<()> {
        if let Some(actual_content) = labels.get(expected_label) {
            if expected_content == actual_content {
                Ok(())
            } else {
                Err(Error::UnexpectedLabelContent {
                    label: expected_label,
                    expected_content: expected_content.into(),
                    actual_content: actual_content.into(),
                })
            }
        } else {
            Err(Error::MissingLabel {
                label: expected_label,
            })
        }
    }

    /// Checks that the given `labels` contain all given `expected_labels` with
    /// the given `expected_contents`.
    fn check_labels(
        labels: &BTreeMap<String, String>,
        expected_labels: &[&'static str],
        expected_contents: &[&str],
    ) -> Result<()> {
        for (label, content) in expected_labels.iter().zip(expected_contents) {
            Self::check_label(labels, label, content)?;
        }

        Ok(())
    }

    /// Finalizes the cluster creation and deletes all orphaned resources.
    ///
    /// The orphaned resources of all kinds of resources which implement the [`ClusterResource`]
    /// trait, are deleted. A resource is seen as orphaned if it is labelled as if it belongs to
    /// this cluster instance but was not added to the cluster resources before.
    ///
    /// The following resource labels are compared:
    /// * `app.kubernetes.io/instance`
    /// * `app.kubernetes.io/managed-by`
    /// * `app.kubernetes.io/name`
    ///
    /// # Arguments
    ///
    /// * `client` - The client which is used to access Kubernetes
    pub async fn delete_orphaned_resources(self, client: &Client) -> Result<()> {
        // We warn late about unmatched object overrides, as every override is matched against
        // each object individually (by apiVersion, kind, name and namespace). An override that
        // e.g. targets the discovery ConfigMap will therefore not match any of the rolegroup
        // ConfigMaps, so whether an override matched nothing at all can only be determined once
        // all objects have been added.
        // As this function consumes `self` and finalizes the cluster creation, it is the last
        // point at which we can do so without requiring an extra call in every operator.
        // The downside is that the warnings are lost in case reconciliation fails earlier.
        self.warn_about_unmatched_object_overrides();

        // We can only delete Listeners in case the "crds" feature is enabled, otherwise it's a NOP.
        #[cfg(feature = "crds")]
        let delete_listeners = self
            .delete_orphaned_resources_of_kind::<crate::crd::listener::v1alpha1::Listener>(client);
        #[cfg(not(feature = "crds"))]
        let delete_listeners = async { Ok(()) };

        tokio::try_join!(
            self.delete_orphaned_resources_of_kind::<Service>(client),
            self.delete_orphaned_resources_of_kind::<StatefulSet>(client),
            self.delete_orphaned_resources_of_kind::<DaemonSet>(client),
            self.delete_orphaned_resources_of_kind::<Deployment>(client),
            self.delete_orphaned_resources_of_kind::<Job>(client),
            self.delete_orphaned_resources_of_kind::<ConfigMap>(client),
            self.delete_orphaned_resources_of_kind::<Secret>(client),
            self.delete_orphaned_resources_of_kind::<ServiceAccount>(client),
            self.delete_orphaned_resources_of_kind::<RoleBinding>(client),
            self.delete_orphaned_resources_of_kind::<PodDisruptionBudget>(client),
            self.delete_orphaned_resources_of_kind::<NetworkPolicy>(client),
            delete_listeners
        )?;

        Ok(())
    }

    /// Warns about every object override that did not match any of the added resources.
    fn warn_about_unmatched_object_overrides(&self) {
        for (index, object_override) in self
            .object_overrides
            .unmatched(&self.matched_object_overrides)
        {
            let (api_version, kind) = object_override
                .types
                .as_ref()
                .map_or(("<not set>", "<not set>"), |types| {
                    (types.api_version.as_str(), types.kind.as_str())
                });
            let name = object_override
                .metadata
                .name
                .as_deref()
                .unwrap_or("<not set>");
            let namespace = object_override
                .metadata
                .namespace
                .as_deref()
                .unwrap_or("<not set>");

            warn!(
                object_override.index = index,
                k8s.object.api_version = api_version,
                k8s.object.kind = kind,
                k8s.object.name = name,
                k8s.namespace.name = namespace,
                cluster_namespace = self.namespace,
                "objectOverride did not match any object created for this cluster and therefore had \
                no effect. Please check that apiVersion, kind and metadata.name are correct and that \
                metadata.namespace matches the cluster namespace."
            );
        }
    }

    /// Deletes all deployed resources of the given kind which are labelled as if they belong to
    /// this cluster instance but are not contained in the given list.
    ///
    /// If it is forbidden to list the resources of the given kind then it is assumed that the
    /// caller is not in charge of these resources, the deletion is skipped, and no error is
    /// returned.
    ///
    /// # Arguments
    ///
    /// * `client` - The client which is used to access Kubernetes
    ///
    /// # Errors
    ///
    /// If a deployed resource does not contain a UID then an [`Error::MissingObjectKey`] is
    /// returned.
    async fn delete_orphaned_resources_of_kind<T: ClusterResource>(
        &self,
        client: &Client,
    ) -> Result<()> {
        if !self.apply_strategy.delete_orphans() {
            debug!(
                "Skip deleting orphaned resources because of [{}] strategy.",
                self.apply_strategy
            );
            return Ok(());
        }

        match self.list_deployed_cluster_resources::<T>(client).await {
            Ok(deployed_cluster_resources) => {
                let mut orphaned_resources = Vec::new();

                for resource in deployed_cluster_resources {
                    let resource_id = resource.uid().context(MissingObjectKeySnafu {
                        key: "metadata/uid",
                    })?;
                    if !self.resource_ids.contains(&resource_id) {
                        orphaned_resources.push(resource);
                    }
                }

                if !orphaned_resources.is_empty() {
                    info!(
                        "Deleting orphaned {}: {}",
                        T::plural(&()),
                        ClusterResources::print_resources(&orphaned_resources),
                    );
                    for resource in &orphaned_resources {
                        client
                            .delete(resource)
                            .await
                            .context(DeleteOrphanedResourceSnafu)?;
                    }
                }

                Ok(())
            }
            Err(crate::client::Error::ListResources {
                source: kube::Error::Api(s),
            }) if s.is_forbidden() => {
                debug!(
                    "Skipping deletion of orphaned {} because the operator is not allowed to list \
                      them and is therefore probably not in charge of them.",
                    T::plural(&())
                );
                Ok(())
            }
            Err(error) => Err(error).context(ListClusterResourcesSnafu),
        }
    }

    /// Creates a string containing the names and if present namespaces of the given resources
    /// sorted by name and separated with commas.
    fn print_resources<T: ClusterResource>(resources: &[T]) -> String {
        let mut output = resources
            .iter()
            .map(ClusterResources::print_resource)
            .collect::<Vec<_>>();
        output.sort();
        output.join(", ")
    }

    /// Creates a string containing the name and if present namespace of the given resource.
    fn print_resource<T: ClusterResource>(resource: &T) -> String {
        if let Some(namespace) = resource.namespace() {
            format!("{name}.{namespace}", name = resource.name_any())
        } else {
            resource.name_any()
        }
    }

    /// Lists the deployed resources with instance, name, and managed-by labels equal to this
    /// cluster instance.
    ///
    /// # Arguments
    ///
    /// * `client` - The client which is used to access Kubernetes
    async fn list_deployed_cluster_resources<T: ClusterResource>(
        &self,
        client: &Client,
    ) -> crate::client::Result<Vec<T>> {
        let label_selector = LabelSelector {
            match_expressions: Some(vec![
                LabelSelectorRequirement {
                    key: K8S_APP_INSTANCE_KEY.into(),
                    operator: "In".into(),
                    values: Some(vec![self.app_instance.clone()]),
                },
                LabelSelectorRequirement {
                    key: K8S_APP_NAME_KEY.into(),
                    operator: "In".into(),
                    values: Some(vec![self.app_name.clone()]),
                },
                LabelSelectorRequirement {
                    key: K8S_APP_MANAGED_BY_KEY.into(),
                    operator: "In".into(),
                    values: Some(vec![self.manager.clone()]),
                },
            ]),
            ..Default::default()
        };

        let mut resources = client
            .list_with_label_selector::<T>(&self.namespace, &label_selector)
            .await?;

        // filter out objects without a direct ownership relationship, for example:
        // - indirect ownership where the labels are still propagated
        // - objects owned by versions of the cluster recreated before/after the current snapshot
        resources.retain(|resource| {
            resource
                .meta()
                .owner_references
                .iter()
                .flatten()
                .any(|reference| reference.uid == self.cluster_uid)
        });

        Ok(resources)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use k8s_openapi::{
        api::{
            core::v1::ConfigMap,
            networking::v1::{NetworkPolicy, NetworkPolicySpec},
        },
        apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta, OwnerReference},
    };
    use kube::{Resource, ResourceExt};

    use super::{ClusterResourceApplyStrategy, ClusterResources};
    use crate::{
        client::{Client, initialize_operator},
        deep_merger::ObjectOverrides,
        kvp::consts::{K8S_APP_INSTANCE_KEY, K8S_APP_MANAGED_BY_KEY, K8S_APP_NAME_KEY},
        utils::{cluster_info::KubernetesClusterInfoOptions, format_full_controller_name},
        v2::builder::network_policy::PolicyType,
    };

    const APP_NAME: &str = "orphan-test";
    const OPERATOR_NAME: &str = "orphan-test.stackable.tech";
    const CONTROLLER_NAME: &str = "orphantestcluster";

    fn test_cluster_info_opts() -> KubernetesClusterInfoOptions {
        KubernetesClusterInfoOptions {
            kubernetes_cluster_domain: Some(
                "fake-cluster.local"
                    .parse()
                    .expect("hard-coded cluster domain must be valid"),
            ),
            kubernetes_node_name: "fake-node-name".to_string(),
        }
    }

    /// A NetworkPolicy with the labels the operator uses to find the cluster's resources. It
    /// selects no Pod, so it doesn't change anything in the test cluster's network.
    fn network_policy(
        name: &str,
        namespace: &str,
        labels: &BTreeMap<String, String>,
        owner_references: Option<Vec<OwnerReference>>,
    ) -> NetworkPolicy {
        NetworkPolicy {
            metadata: ObjectMeta {
                name: Some(name.to_owned()),
                namespace: Some(namespace.to_owned()),
                labels: Some(labels.clone()),
                owner_references,
                ..ObjectMeta::default()
            },
            spec: Some(NetworkPolicySpec {
                pod_selector: Some(LabelSelector {
                    match_labels: Some(BTreeMap::from([(
                        "app".to_owned(),
                        "orphan-test-matches-no-pod".to_owned(),
                    )])),
                    ..LabelSelector::default()
                }),
                policy_types: Some(vec![PolicyType::Ingress.to_string()]),
                ..NetworkPolicySpec::default()
            }),
        }
    }

    /// One reconcile of the cluster: applies `generated`, if given, and deletes every resource of
    /// the cluster that this reconcile didn't add.
    async fn reconcile(client: &Client, cluster: &ConfigMap, generated: Option<NetworkPolicy>) {
        let object_overrides = ObjectOverrides::default();
        let mut cluster_resources = ClusterResources::new(
            APP_NAME,
            OPERATOR_NAME,
            CONTROLLER_NAME,
            &cluster.object_ref(&()),
            ClusterResourceApplyStrategy::Default,
            &object_overrides,
        )
        .expect("ClusterResources not created");
        if let Some(network_policy) = generated {
            cluster_resources
                .add(client, network_policy)
                .await
                .expect("generated policy not applied");
        }
        // Boxed, because the future joins the deletion of every resource kind
        // (clippy::large_futures).
        Box::pin(cluster_resources.delete_orphaned_resources(client))
            .await
            .expect("orphaned resources not deleted");
    }

    /// A NetworkPolicy the operator stops generating gets deleted, a NetworkPolicy with the same
    /// labels that the cluster doesn't own (e.g. one a user added) stays.
    #[tokio::test]
    #[ignore = "Tests depending on Kubernetes are not ran by default"]
    async fn k8s_test_delete_orphaned_network_policies() {
        // ClusterResources applies with server-side apply, which needs a field manager.
        let client = initialize_operator(Some(OPERATOR_NAME.to_owned()), &test_cluster_info_opts())
            .await
            .expect("KUBECONFIG variable must be configured.");
        let namespace = client.default_namespace.clone();

        // Stands in for the stacklet: any namespaced object with a UID can own the policies.
        let cluster = client
            .create(&ConfigMap {
                metadata: ObjectMeta {
                    name: Some("orphan-test-cluster".to_owned()),
                    namespace: Some(namespace.clone()),
                    ..ObjectMeta::default()
                },
                ..ConfigMap::default()
            })
            .await
            .expect("cluster stand-in not created");
        let labels = BTreeMap::from([
            (K8S_APP_INSTANCE_KEY.to_owned(), cluster.name_any()),
            (K8S_APP_NAME_KEY.to_owned(), APP_NAME.to_owned()),
            (
                K8S_APP_MANAGED_BY_KEY.to_owned(),
                format_full_controller_name(OPERATOR_NAME, CONTROLLER_NAME),
            ),
        ]);

        // U: same labels, not owned by the cluster.
        client
            .create(&network_policy(
                "orphan-test-user",
                &namespace,
                &labels,
                None,
            ))
            .await
            .expect("user policy not created");

        // Reconcile 1: the operator generates P.
        let generated = network_policy(
            "orphan-test-generated",
            &namespace,
            &labels,
            cluster.controller_owner_ref(&()).map(|owner| vec![owner]),
        );
        reconcile(&client, &cluster, Some(generated)).await;
        let generated_after_first = client
            .get_opt::<NetworkPolicy>("orphan-test-generated", &namespace)
            .await
            .expect("generated policy not readable");

        // Reconcile 2: the operator no longer generates P.
        reconcile(&client, &cluster, None).await;
        let generated_after_second = client
            .get_opt::<NetworkPolicy>("orphan-test-generated", &namespace)
            .await
            .expect("generated policy not readable");
        let user_after_second = client
            .get_opt::<NetworkPolicy>("orphan-test-user", &namespace)
            .await
            .expect("user policy not readable");

        // Clean up before asserting, and only what is still there. Deleting the cluster stand-in
        // garbage-collects P if it is still there.
        if let Some(user_policy) = &user_after_second {
            client
                .delete(user_policy)
                .await
                .expect("user policy not deleted");
        }
        client
            .delete(&cluster)
            .await
            .expect("cluster stand-in not deleted");

        assert!(
            generated_after_first.is_some(),
            "the generated policy was not applied"
        );
        assert!(
            generated_after_second.is_none(),
            "the policy the operator stopped generating was not deleted"
        );
        assert!(
            user_after_second.is_some(),
            "a policy the cluster doesn't own was deleted"
        );
    }
}
