use std::{fmt::Display, str::FromStr};

use indoc::formatdoc;
use snafu::{OptionExt, ResultExt, Snafu};
use strum::{EnumDiscriminants, IntoStaticStr};

use crate::{
    builder::pod::{container::FieldPathEnvVar, resources::ResourceRequirementsBuilder},
    commons::product_image_selection::ResolvedProductImage,
    constant,
    k8s_openapi::api::core::v1::{Container, VolumeMount},
    product_logging::{
        framework::VECTOR_CONFIG_FILE,
        spec::{
            AppenderConfig, AutomaticContainerLogConfig, ConfigMapLogConfig,
            ContainerLogConfigChoice, CustomContainerLogConfig, LogLevel, Logging,
        },
    },
    utils::COMMON_BASH_TRAP_FUNCTIONS,
    v2::{
        builder::pod::container::{EnvVarName, EnvVarSet, new_container_builder},
        role_group_utils,
        types::kubernetes::{ConfigMapKey, ConfigMapName, ContainerName, VolumeName},
    },
};

// Copy of the private constant `stackable_operator::product_logging::framework::STACKABLE_CONFIG_DIR`
const STACKABLE_CONFIG_DIR: &str = "/stackable/config";

// Copy of the private constant `stackable_operator::product_logging::framework::VECTOR_LOG_DIR`
const VECTOR_CONTROL_DIR: &str = "_vector";

// Copy of the private constant `stackable_operator::product_logging::framework::VECTOR_STATE_DIR`
const VECTOR_STATE_DIR: &str = "_vector-state";

// Copy of the private constant `stackable_operator::product_logging::framework::SHUTDOWN_FILE`
const SHUTDOWN_FILE: &str = "shutdown";

// Public variant of `stackable_operator::product_logging::framework::STACKABLE_LOG_DIR`
/// Directory where the logs are stored
pub const STACKABLE_LOG_DIR: &str = "/stackable/log";

// Copy of the private constant `stackable_operator::product_logging::framework::VECTOR_AGGREGATOR_CM_KEY`
constant!(VECTOR_AGGREGATOR_CM_KEY: ConfigMapKey = "ADDRESS");

constant!(ENV_VAR_NAME_VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS: EnvVarName = "VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS");

// Bounds how long an unreachable aggregator can delay the end of the Pod (Vector default: 60 s).
const VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS: &str = "10";

// Copy of the private constant `stackable_operator::product_logging::framework::VECTOR_AGGREGATOR_ADDRESS`
constant!(ENV_VAR_NAME_VECTOR_AGGREGATOR_ADDRESS: EnvVarName = "VECTOR_AGGREGATOR_ADDRESS");

constant!(ENV_VAR_NAME_CLUSTER_NAME: EnvVarName = "CLUSTER_NAME");
constant!(ENV_VAR_NAME_DATA_DIR: EnvVarName = "DATA_DIR");
constant!(ENV_VAR_NAME_LOG_DIR: EnvVarName = "LOG_DIR");
constant!(ENV_VAR_NAME_NAMESPACE: EnvVarName = "NAMESPACE");
constant!(ENV_VAR_NAME_ROLE_GROUP_NAME: EnvVarName = "ROLE_GROUP_NAME");
constant!(ENV_VAR_NAME_ROLE_NAME: EnvVarName = "ROLE_NAME");
constant!(ENV_VAR_NAME_VECTOR_CONFIG_YAML: EnvVarName = "VECTOR_CONFIG_YAML");
constant!(ENV_VAR_NAME_VECTOR_FILE_LOG_LEVEL: EnvVarName = "VECTOR_FILE_LOG_LEVEL");
constant!(ENV_VAR_NAME_VECTOR_LOG: EnvVarName = "VECTOR_LOG");

#[derive(Debug, EnumDiscriminants, Snafu)]
#[strum_discriminants(derive(IntoStaticStr))]
pub enum Error {
    #[snafu(display("failed to get the container log configuration"))]
    GetContainerLogConfiguration { container: String },

    #[snafu(display("failed to parse the container name"))]
    ParseContainerName {
        source: crate::v2::macros::attributed_string_type::Error,
    },
}

type Result<T, E = Error> = std::result::Result<T, E>;

/// Validated [`ContainerLogConfigChoice`]
///
/// The ConfigMap name in the Custom variant is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidatedContainerLogConfigChoice {
    Automatic(AutomaticContainerLogConfig),
    Custom(ConfigMapName),
}

/// Validated [`ContainerLogConfigChoice`] for the Vector container
///
/// It includes the discovery ConfigMap name of the Vector aggregator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorContainerLogConfig {
    pub log_config: ValidatedContainerLogConfigChoice,
    pub vector_aggregator_config_map_name: ConfigMapName,
}

/// Validates the log configuration of the container
pub fn validate_logging_configuration_for_container<T>(
    logging: &Logging<T>,
    container: &T,
) -> Result<ValidatedContainerLogConfigChoice>
where
    T: Clone + Display + Ord,
{
    let container_log_config_choice = logging
        .containers
        .get(container)
        .and_then(|container_log_config| container_log_config.choice.as_ref())
        // This should never happen because default configurations should have been set for all
        // containers.
        .context(GetContainerLogConfigurationSnafu {
            container: container.to_string(),
        })?;

    let validated_container_log_config_choice = match container_log_config_choice {
        ContainerLogConfigChoice::Automatic(automatic_log_config) => {
            ValidatedContainerLogConfigChoice::Automatic(automatic_log_config.clone())
        }
        ContainerLogConfigChoice::Custom(CustomContainerLogConfig {
            custom: ConfigMapLogConfig { config_map },
        }) => ValidatedContainerLogConfigChoice::Custom(
            ConfigMapName::from_str(config_map).context(ParseContainerNameSnafu)?,
        ),
    };

    Ok(validated_container_log_config_choice)
}

fn sidecar_vector_container(
    container_name: &ContainerName,
    image: &ResolvedProductImage,
    vector_container_log_config: &VectorContainerLogConfig,
    resource_names: &role_group_utils::ResourceNames,
    log_config_volume_name: &VolumeName,
    log_volume_name: &VolumeName,
    extra_env_vars: EnvVarSet,
) -> Container {
    let log_level = if let ValidatedContainerLogConfigChoice::Automatic(log_config) =
        &vector_container_log_config.log_config
    {
        log_config.root_log_level()
    } else {
        LogLevel::default()
    };
    let vector_file_log_level =
        if let ValidatedContainerLogConfigChoice::Automatic(AutomaticContainerLogConfig {
            file: Some(AppenderConfig {
                level: Some(log_level),
            }),
            ..
        }) = vector_container_log_config.log_config
        {
            log_level
        } else {
            LogLevel::default()
        };

    let env_vars = EnvVarSet::new()
        .with_value(&ENV_VAR_NAME_CLUSTER_NAME, &resource_names.cluster_name)
        .with_value(
            &ENV_VAR_NAME_DATA_DIR,
            format!("{STACKABLE_LOG_DIR}/{VECTOR_STATE_DIR}"),
        )
        .with_value(&ENV_VAR_NAME_LOG_DIR, STACKABLE_LOG_DIR)
        .with_field_path(&ENV_VAR_NAME_NAMESPACE, &FieldPathEnvVar::Namespace)
        .with_value(
            &ENV_VAR_NAME_ROLE_GROUP_NAME,
            &resource_names.role_group_name,
        )
        .with_value(&ENV_VAR_NAME_ROLE_NAME, &resource_names.role_name)
        .with_config_map_key_ref(
            &ENV_VAR_NAME_VECTOR_AGGREGATOR_ADDRESS,
            &vector_container_log_config.vector_aggregator_config_map_name,
            &VECTOR_AGGREGATOR_CM_KEY,
        )
        .with_value(
            &ENV_VAR_NAME_VECTOR_CONFIG_YAML,
            format!("{STACKABLE_CONFIG_DIR}/{VECTOR_CONFIG_FILE}"),
        )
        .with_value(
            &ENV_VAR_NAME_VECTOR_FILE_LOG_LEVEL,
            vector_file_log_level.to_vector_literal(),
        )
        .with_value(&ENV_VAR_NAME_VECTOR_LOG, log_level.to_vector_literal())
        .merge(extra_env_vars);

    let resources = ResourceRequirementsBuilder::new()
        .with_cpu_request("250m")
        .with_cpu_limit("500m")
        .with_memory_request("128Mi")
        .with_memory_limit("128Mi")
        .build();

    new_container_builder(container_name)
            .image_from_product_image(image)
            .command(vec![
                "/bin/bash".to_string(),
                "-x".to_string(),
                "-euo".to_string(),
                "pipefail".to_string(),
                "-c".to_string(),
            ])
            .args(vec![format!(
                "mkdir --parents {STACKABLE_LOG_DIR}/{VECTOR_STATE_DIR}\n\
                # Vector will ignore SIGTERM (as PID != 1) and must be shut down by writing a shutdown trigger file\n\
                /stackable/bin/vector-with-env-var-interpolation & vector_pid=$!\n\
                if [ ! -f \"{vector_control_directory}/{SHUTDOWN_FILE}\" ]; then\n\
                    mkdir -p {vector_control_directory}\n\
                    inotifywait -qq --event create {vector_control_directory};\n\
                fi\n\
                sleep 1\n\
                kill $vector_pid",
                vector_control_directory = format!("{STACKABLE_LOG_DIR}/{VECTOR_CONTROL_DIR}"),
            )])
            .add_env_vars(env_vars)
            .add_volume_mounts([
                VolumeMount {
                    mount_path: format!(
                        "{STACKABLE_CONFIG_DIR}/{VECTOR_CONFIG_FILE}"
                    ),
                    name: log_config_volume_name.to_string(),
                    read_only: Some(true),
                    sub_path: Some(VECTOR_CONFIG_FILE.to_owned()),
                    ..VolumeMount::default()
                },
                VolumeMount {
                    mount_path: STACKABLE_LOG_DIR.to_owned(),
                    name: log_volume_name.to_string(),
                    ..VolumeMount::default()
                },
            ])
            .expect("The mount paths are statically defined and there should be no duplicates.")
            .resources(resources)
            .build()
}

/// How [`vector_container`] runs Vector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VectorContainerMode {
    /// A sidecar as a regular container beside the main containers, to be added with
    /// [`PodBuilder::add_container`](crate::builder::pod::PodBuilder::add_container). Vector stops
    /// once the main container writes the shutdown file.
    Sidecar,

    /// A [native sidecar](https://kubernetes.io/docs/concepts/workloads/pods/sidecar-containers/),
    /// i.e. an init container with `restartPolicy: Always`, to be added with
    /// [`PodBuilder::add_native_sidecar`](crate::builder::pod::PodBuilder::add_native_sidecar).
    ///
    /// Vector ignores the shutdown file. The kubelet sends SIGTERM to native sidecars after all
    /// regular containers have exited. The SIGTERM is forwarded to Vector, which then sends the
    /// remaining logs. If Vector crashes, the container exits and the kubelet restarts it.
    ///
    /// `VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS` is set to 10 unless `extra_env_vars` sets it.
    NativeSidecar,
}

/// Builds the Vector container
#[allow(clippy::too_many_arguments)]
pub fn vector_container(
    container_name: &ContainerName,
    image: &ResolvedProductImage,
    vector_container_log_config: &VectorContainerLogConfig,
    resource_names: &role_group_utils::ResourceNames,
    log_config_volume_name: &VolumeName,
    log_volume_name: &VolumeName,
    extra_env_vars: EnvVarSet,
    mode: VectorContainerMode,
) -> Container {
    match mode {
        VectorContainerMode::Sidecar => sidecar_vector_container(
            container_name,
            image,
            vector_container_log_config,
            resource_names,
            log_config_volume_name,
            log_volume_name,
            extra_env_vars,
        ),
        VectorContainerMode::NativeSidecar => {
            let mut container = sidecar_vector_container(
                container_name,
                image,
                vector_container_log_config,
                resource_names,
                log_config_volume_name,
                log_volume_name,
                EnvVarSet::new()
                    .with_value(
                        &ENV_VAR_NAME_VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS,
                        VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS,
                    )
                    .merge(extra_env_vars),
            );

            container.restart_policy = Some("Always".to_owned());

            // `DATA_DIR` is set by `sidecar_vector_container`.
            container.args = Some(vec![formatdoc! {"
                {COMMON_BASH_TRAP_FUNCTIONS}
                mkdir --parents \"$DATA_DIR\"
                prepare_signal_handlers
                /stackable/bin/vector-with-env-var-interpolation &
                wait_for_termination $!"
            }]);

            container
        }
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use serde_json::json;

    use super::{
        ENV_VAR_NAME_CLUSTER_NAME, ENV_VAR_NAME_DATA_DIR, ENV_VAR_NAME_LOG_DIR,
        ENV_VAR_NAME_NAMESPACE, ENV_VAR_NAME_ROLE_GROUP_NAME, ENV_VAR_NAME_ROLE_NAME,
        ENV_VAR_NAME_VECTOR_AGGREGATOR_ADDRESS, ENV_VAR_NAME_VECTOR_CONFIG_YAML,
        ENV_VAR_NAME_VECTOR_FILE_LOG_LEVEL, ENV_VAR_NAME_VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS,
        ENV_VAR_NAME_VECTOR_LOG, ErrorDiscriminants, VECTOR_AGGREGATOR_CM_KEY,
        ValidatedContainerLogConfigChoice, VectorContainerLogConfig, VectorContainerMode,
        validate_logging_configuration_for_container, vector_container,
    };
    use crate::{
        commons::product_image_selection::ResolvedProductImage,
        k8s_openapi::api::core::v1::EnvVar,
        kvp::LabelValue,
        product_logging::spec::{
            AutomaticContainerLogConfig, ConfigMapLogConfig, ContainerLogConfig,
            ContainerLogConfigChoice, CustomContainerLogConfig, Logging,
        },
        utils::COMMON_BASH_TRAP_FUNCTIONS,
        v2::{
            builder::pod::container::{EnvVarName, EnvVarSet},
            role_group_utils,
            types::{
                kubernetes::{ConfigMapName, ContainerName, VolumeName},
                operator::{ClusterName, RoleGroupName, RoleName},
            },
        },
    };

    #[test]
    fn test_constants() {
        // Test that dereferencing the constants does not panic.
        let _ = VECTOR_AGGREGATOR_CM_KEY;
        let _ = ENV_VAR_NAME_VECTOR_AGGREGATOR_ADDRESS;
        let _ = ENV_VAR_NAME_CLUSTER_NAME;
        let _ = ENV_VAR_NAME_DATA_DIR;
        let _ = ENV_VAR_NAME_LOG_DIR;
        let _ = ENV_VAR_NAME_NAMESPACE;
        let _ = ENV_VAR_NAME_ROLE_GROUP_NAME;
        let _ = ENV_VAR_NAME_ROLE_NAME;
        let _ = ENV_VAR_NAME_VECTOR_CONFIG_YAML;
        let _ = ENV_VAR_NAME_VECTOR_FILE_LOG_LEVEL;
        let _ = ENV_VAR_NAME_VECTOR_LOG;
        let _ = &*ENV_VAR_NAME_VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS;
    }

    #[test]
    fn test_validate_logging_configuration_for_container_ok_automatic_log_config() {
        let logging = Logging {
            enable_vector_agent: false,
            containers: [(
                "container",
                ContainerLogConfig {
                    choice: Some(ContainerLogConfigChoice::Automatic(
                        AutomaticContainerLogConfig::default(),
                    )),
                },
            )]
            .into(),
        };

        assert_eq!(
            ValidatedContainerLogConfigChoice::Automatic(AutomaticContainerLogConfig::default()),
            validate_logging_configuration_for_container(&logging, &"container")
                .expect("should be a valid log config")
        );
    }

    #[test]
    fn test_validate_logging_configuration_for_container_ok_custom_log_config() {
        let logging = Logging {
            enable_vector_agent: false,
            containers: [(
                "container",
                ContainerLogConfig {
                    choice: Some(ContainerLogConfigChoice::Custom(CustomContainerLogConfig {
                        custom: ConfigMapLogConfig {
                            config_map: "valid-config-map-name".to_owned(),
                        },
                    })),
                },
            )]
            .into(),
        };

        assert_eq!(
            ValidatedContainerLogConfigChoice::Custom(ConfigMapName::from_str_unsafe(
                "valid-config-map-name"
            )),
            validate_logging_configuration_for_container(&logging, &"container")
                .expect("should be a valid log config")
        );
    }

    #[test]
    fn test_validate_logging_configuration_for_container_err_get_container_log_configuration() {
        let logging_without_container = Logging {
            enable_vector_agent: false,
            containers: [].into(),
        };
        let logging_without_container_log_config_choice = Logging {
            enable_vector_agent: false,
            containers: [("container", ContainerLogConfig { choice: None })].into(),
        };

        assert_eq!(
            Err(ErrorDiscriminants::GetContainerLogConfiguration),
            validate_logging_configuration_for_container(&logging_without_container, &"container")
                .map_err(ErrorDiscriminants::from)
        );

        assert_eq!(
            Err(ErrorDiscriminants::GetContainerLogConfiguration),
            validate_logging_configuration_for_container(
                &logging_without_container_log_config_choice,
                &"container"
            )
            .map_err(ErrorDiscriminants::from)
        );
    }

    #[test]
    fn test_validate_logging_configuration_for_container_err_parse_container_name() {
        let logging = Logging {
            enable_vector_agent: false,
            containers: [(
                "container",
                ContainerLogConfig {
                    choice: Some(ContainerLogConfigChoice::Custom(CustomContainerLogConfig {
                        custom: ConfigMapLogConfig {
                            config_map: "invalid ConfigMap name".to_owned(),
                        },
                    })),
                },
            )]
            .into(),
        };

        assert_eq!(
            Err(ErrorDiscriminants::ParseContainerName),
            validate_logging_configuration_for_container(&logging, &"container")
                .map_err(ErrorDiscriminants::from)
        );
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn test_vector_container() {
        let image = ResolvedProductImage {
            product_version: "1.0.0".to_owned(),
            app_version_label_value: LabelValue::from_str("1.0.0-stackable0.0.0-dev")
                .expect("should be a valid label value"),
            image: "oci.stackable.tech/sdp/product:1.0.0-stackable0.0.0-dev".to_string(),
            image_pull_policy: "Always".to_owned(),
            pull_secrets: None,
        };

        let vector_container_log_config = VectorContainerLogConfig {
            log_config: ValidatedContainerLogConfigChoice::Automatic(
                AutomaticContainerLogConfig::default(),
            ),
            vector_aggregator_config_map_name: ConfigMapName::from_str_unsafe("vector-aggregator"),
        };

        let resource_names = role_group_utils::ResourceNames {
            cluster_name: ClusterName::from_str_unsafe("test-cluster"),
            role_name: RoleName::from_str_unsafe("role"),
            role_group_name: RoleGroupName::from_str_unsafe("role-group"),
        };

        let vector_container = vector_container(
            &ContainerName::from_str_unsafe("vector"),
            &image,
            &vector_container_log_config,
            &resource_names,
            &VolumeName::from_str_unsafe("config"),
            &VolumeName::from_str_unsafe("log"),
            EnvVarSet::new().with_value(&EnvVarName::from_str_unsafe("CUSTOM_ENV"), "test"),
            VectorContainerMode::Sidecar,
        );

        assert_eq!(
            json!(
            {
                "args": [
                    concat!(
                        "mkdir --parents /stackable/log/_vector-state\n",
                        "# Vector will ignore SIGTERM (as PID != 1) and must be shut down by writing a shutdown trigger file\n",
                        "/stackable/bin/vector-with-env-var-interpolation & vector_pid=$!\n",
                        "if [ ! -f \"/stackable/log/_vector/shutdown\" ]; then\n",
                        "mkdir -p /stackable/log/_vector\n",
                        "inotifywait -qq --event create /stackable/log/_vector;\n",
                        "fi\n",
                        "sleep 1\n",
                        "kill $vector_pid"
                    ),
                ],
                "command": [
                    "/bin/bash",
                    "-x",
                    "-euo",
                    "pipefail",
                    "-c",
                ],
                "env": [
                    {
                        "name": "CLUSTER_NAME",
                        "value": "test-cluster",
                    },
                    {
                        "name": "CUSTOM_ENV",
                        "value": "test",
                    },
                    {
                        "name": "DATA_DIR",
                        "value": "/stackable/log/_vector-state",
                    },
                    {
                        "name": "LOG_DIR",
                        "value": "/stackable/log",
                    },
                    {
                        "name": "NAMESPACE",
                        "valueFrom": {
                            "fieldRef": {
                                "fieldPath": "metadata.namespace",
                            },
                        },
                    },
                    {
                        "name": "ROLE_GROUP_NAME",
                        "value": "role-group",
                    },
                    {
                        "name": "ROLE_NAME",
                        "value": "role",
                    },
                    {
                        "name": "VECTOR_AGGREGATOR_ADDRESS",
                        "valueFrom": {
                            "configMapKeyRef": {
                                "key": "ADDRESS",
                                "name": "vector-aggregator",
                            },
                        },
                    },
                    {
                        "name": "VECTOR_CONFIG_YAML",
                        "value": "/stackable/config/vector.yaml",
                    },
                    {
                        "name": "VECTOR_FILE_LOG_LEVEL",
                        "value": "info",
                    },
                    {
                        "name": "VECTOR_LOG",
                        "value": "info",
                    },
                ],
                "image": "oci.stackable.tech/sdp/product:1.0.0-stackable0.0.0-dev",
                "imagePullPolicy": "Always",
                "name": "vector",
                "resources": {
                    "limits": {
                        "cpu": "500m",
                        "memory": "128Mi",
                    },
                    "requests": {
                        "cpu": "250m",
                        "memory": "128Mi",
                    },
                },
                "securityContext": {
                    "allowPrivilegeEscalation": false,
                    "capabilities": {
                        "drop": ["ALL"],
                    },
                },
                "volumeMounts": [
                    {
                        "mountPath": "/stackable/config/vector.yaml",
                        "name": "config",
                        "readOnly": true,
                        "subPath": "vector.yaml",
                    },
                    {
                        "mountPath": "/stackable/log",
                        "name": "log",
                    },
                ],
            }),
            serde_json::to_value(vector_container).expect("should be serializable")
        );
    }
    #[test]
    fn test_vector_container_native_sidecar() {
        let image = ResolvedProductImage {
            product_version: "1.0.0".to_owned(),
            app_version_label_value: LabelValue::from_str("1.0.0-stackable0.0.0-dev")
                .expect("should be a valid label value"),
            image: "oci.stackable.tech/sdp/product:1.0.0-stackable0.0.0-dev".to_string(),
            image_pull_policy: "Always".to_owned(),
            pull_secrets: None,
        };
        let vector_container_log_config = VectorContainerLogConfig {
            log_config: ValidatedContainerLogConfigChoice::Automatic(
                AutomaticContainerLogConfig::default(),
            ),
            vector_aggregator_config_map_name: ConfigMapName::from_str_unsafe("vector-aggregator"),
        };
        let resource_names = role_group_utils::ResourceNames {
            cluster_name: ClusterName::from_str_unsafe("test-cluster"),
            role_name: RoleName::from_str_unsafe("role"),
            role_group_name: RoleGroupName::from_str_unsafe("role-group"),
        };
        let extra_env_vars =
            || EnvVarSet::new().with_value(&EnvVarName::from_str_unsafe("CUSTOM_ENV"), "test");
        let build = |mode: VectorContainerMode, extra_env_vars: EnvVarSet| {
            vector_container(
                &ContainerName::from_str_unsafe("vector"),
                &image,
                &vector_container_log_config,
                &resource_names,
                &VolumeName::from_str_unsafe("config"),
                &VolumeName::from_str_unsafe("log"),
                extra_env_vars,
                mode,
            )
        };

        let mut native = build(VectorContainerMode::NativeSidecar, extra_env_vars());
        let mut expected = build(VectorContainerMode::Sidecar, extra_env_vars());

        // Apart from these three fields, the native sidecar is the sidecar.
        expected.restart_policy = Some("Always".to_owned());
        expected.args = Some(vec![format!(
            "{COMMON_BASH_TRAP_FUNCTIONS}\n\
            mkdir --parents \"$DATA_DIR\"\n\
            prepare_signal_handlers\n\
            /stackable/bin/vector-with-env-var-interpolation &\n\
            wait_for_termination $!"
        )]);
        let mut expected_env = expected.env.take().expect("vector_container sets env vars");
        expected_env.push(EnvVar {
            name: "VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS".to_owned(),
            value: Some("10".to_owned()),
            ..EnvVar::default()
        });
        expected_env.sort_by(|a, b| a.name.cmp(&b.name));
        let mut native_env = native.env.take().expect("vector_container sets env vars");
        native_env.sort_by(|a, b| a.name.cmp(&b.name));

        assert_eq!(native_env, expected_env);
        assert_eq!(native, expected);

        let overridden = build(
            VectorContainerMode::NativeSidecar,
            EnvVarSet::new().with_value(&ENV_VAR_NAME_VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS, "30"),
        );
        let limits: Vec<_> = overridden
            .env
            .expect("vector_container sets env vars")
            .into_iter()
            .filter(|env_var| env_var.name == "VECTOR_GRACEFUL_SHUTDOWN_LIMIT_SECS")
            .map(|env_var| env_var.value)
            .collect();
        assert_eq!(limits, [Some("30".to_owned())]);
    }
}
