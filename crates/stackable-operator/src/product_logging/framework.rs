//! Log aggregation framework

use std::{cmp, fmt::Write, ops::Mul};

use indoc::formatdoc;
use snafu::{ResultExt, Snafu};

use crate::{
    builder::{self, pod::container::ContainerBuilder},
    commons::product_image_selection::ResolvedProductImage,
    k8s_openapi::{
        api::core::v1::{Container, ResourceRequirements},
        apimachinery::pkg::api::resource::Quantity,
    },
    kube::Resource,
    memory::{BinaryMultiple, MemoryQuantity},
    product_logging::spec::{
        AutomaticContainerLogConfig, ContainerLogConfig, ContainerLogConfigChoice, LogLevel,
    },
    role_utils::RoleGroupRef,
};

/// Config directory used in the Vector log agent container
const STACKABLE_CONFIG_DIR: &str = "/stackable/config";

/// Directory in the Vector container which contains a subdirectory for every container which
/// themselves contain the corresponding log files
const STACKABLE_LOG_DIR: &str = "/stackable/log";

/// Subdirectory of the log directory containing files to control the Vector instance
const VECTOR_LOG_DIR: &str = "_vector";

/// Subdirectory of the log directory containing the Vector state data
const VECTOR_STATE_DIR: &str = "_vector-state";

/// File to signal that Vector should be gracefully shut down
const SHUTDOWN_FILE: &str = "shutdown";

/// File name of the Vector config file
pub const VECTOR_CONFIG_FILE: &str = "vector.yaml";

/// Key in the discovery ConfigMap that holds the vector aggregator address
const VECTOR_AGGREGATOR_CM_KEY: &str = "ADDRESS";

/// Name of the env var in the vector container that holds the vector aggregator address
const VECTOR_AGGREGATOR_ENV_NAME: &str = "VECTOR_AGGREGATOR_ADDRESS";

#[derive(Debug, Snafu)]
pub enum LoggingError {
    #[snafu(display("failed to create container"))]
    CreateContainer {
        source: builder::pod::container::Error,
    },

    #[snafu(display("failed to add required volumeMounts"))]
    AddVolumeMounts {
        source: builder::pod::container::Error,
    },
}

/// Calculate the size limit for the log volume.
///
/// The size limit must be much larger than the sum of the given maximum log file sizes for the
/// following reasons:
/// - The log file rollover occurs when the log file exceeds the maximum log file size. Depending
///   on the size of the last log entries, the file can be several kilobytes larger than defined.
/// - The actual disk usage depends on the block size of the file system.
/// - OpenShift sometimes reserves more than twice the amount of blocks than needed. For instance,
///   a ZooKeeper log file with 4,127,151 bytes occupied 4,032 blocks. Then log entries were written
///   and the actual file size increased to 4,132,477 bytes which occupied 8,128 blocks.
///
/// This function is meant to be used for log volumes up to a size of approximately 100 MiB. The
/// overhead might not be acceptable for larger volumes, however this needs to be tested
/// beforehand.
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::{meta::ObjectMetaBuilder, pod::PodBuilder},
///     memory::{BinaryMultiple, MemoryQuantity},
/// };
/// # use stackable_operator::product_logging;
///
/// const MAX_INIT_CONTAINER_LOG_FILES_SIZE: MemoryQuantity = MemoryQuantity {
///     value: 1.0,
///     unit: BinaryMultiple::Mebi,
/// };
/// const MAX_MAIN_CONTAINER_LOG_FILES_SIZE: MemoryQuantity = MemoryQuantity {
///     value: 10.0,
///     unit: BinaryMultiple::Mebi,
/// };
///
/// PodBuilder::new()
///     .metadata(ObjectMetaBuilder::default().build())
///     .add_empty_dir_volume(
///         "log",
///         Some(product_logging::framework::calculate_log_volume_size_limit(
///             &[
///                 MAX_INIT_CONTAINER_LOG_FILES_SIZE,
///                 MAX_MAIN_CONTAINER_LOG_FILES_SIZE,
///             ],
///         )),
///     )
///     .unwrap()
///     .build()
///     .unwrap();
/// ```
pub fn calculate_log_volume_size_limit(max_log_files_size: &[MemoryQuantity]) -> Quantity {
    let log_volume_size_limit = max_log_files_size
        .iter()
        .copied()
        .sum::<MemoryQuantity>()
        .scale_to(BinaryMultiple::Mebi)
        // According to the reasons mentioned in the function documentation, the multiplier must be
        // greater than 2. Manual tests with ZooKeeper 3.8 in an OpenShift cluster showed that 3 is
        // absolutely sufficient.
        .mul(3.0)
        // Avoid bulky numbers due to the floating-point arithmetic.
        .ceil();
    log_volume_size_limit.into()
}

/// Runs the EXIT hooks of [`capture_shell_output`] and [`manage_vector_shutdown_file_command`].
///
/// A Bash script has only one EXIT trap, and setting a second one silently replaces the first. So
/// both commands set this same function as the trap, and either can be used alone, or both
/// together in any order. It first waits for the `tee` processes, so the log files are complete,
/// and only then creates the Vector shutdown file, which makes Vector stop.
///
/// A hook only runs in the shell that registered it (`$BASHPID`). A subshell `( … )` inherits the
/// variables and functions of its parent. Without this check, a command run in a subshell would
/// set the trap there and run the parent's hooks when the subshell ends, for example stop Vector
/// while the main script is still running.
const RUN_EXIT_HOOKS_FUNCTION: &str = r#"stackable_run_exit_hooks() {
    if [[ ${stackable_wait_for_tee_shell-} == "$BASHPID" ]]; then
        stackable_wait_for_tee
    fi
    if [[ ${stackable_vector_shutdown_shell-} == "$BASHPID" ]]; then
        stackable_create_vector_shutdown_file
    fi
}"#;

/// Lets a command that is running when the Pod is deleted finish, instead of being killed.
///
/// The EXIT trap makes Bash end the script at once on SIGTERM, killing the running command. A TERM
/// trap the script sets itself runs only after the running command has finished, so this one only
/// notes the signal. [`COMMON_BASH_TRAP_FUNCTIONS`](crate::utils::COMMON_BASH_TRAP_FUNCTIONS)
/// explains the mechanism and what `prepare_signal_handlers` does with the note. A TERM trap the
/// script set before is kept.
const RECORD_SIGTERM: &str = r"stackable_record_sigterm() {
    stackable_sigterm_received=1
}
[[ -n $(trap -p TERM) ]] || trap stackable_record_sigterm TERM";

/// Waits for the `tee` processes in `stackable_tee_pids`, at most for five seconds.
///
/// A `tee` only finishes once every process that can write into its pipe has closed it, usually by
/// exiting. Redirecting the script's stdout and stderr to /dev/null closes the script's end. A
/// background process the script started and that is still running keeps its end open, and `tee`
/// would wait for it forever, so a watchdog kills `tee` after five seconds.
///
/// Five seconds is generous on purpose. Without such a background process, `tee` finishes within
/// milliseconds, but an init container can be slow or resource-constrained, and `tee` then needs a
/// moment to write the last output. The bound only delays a Pod whose script left a background
/// process running.
///
/// `set +e` stays in effect for the rest of the EXIT trap. The script is exiting anyway, and under
/// `set -e` a failing `wait`, `kill` or Vector shutdown hook could replace the script's exit code.
const WAIT_FOR_TEE_FUNCTION: &str = r#"stackable_wait_for_tee() {
    exec > /dev/null 2>&1
    set +e
    { sleep 5; kill "${stackable_tee_pids[@]}"; } &
    wait "${stackable_tee_pids[@]}"
    kill $!
}"#;

/// Create a Bash command which filters stdout and stderr according to the given log configuration
/// and additionally stores the output in log files
///
/// The command must run in the same shell as the commands whose output it captures, so join it
/// with them using `" && "` or a newline.
///
/// When stdout or stderr go to the console and to a file at the same time, they are piped through
/// `tee` processes running in the background. Bash is PID 1 of the container, and when PID 1
/// exits, the kernel kills every other process in the container, often before a `tee` has written
/// the last output to its file. So the command sets an EXIT trap which waits for the `tee`
/// processes, at most for five seconds. A background process that still writes to stdout or
/// stderr delays the exit by that long. This has the following consequences for the caller:
///
/// - The caller must not set its own EXIT trap, because it would replace this one. The trap is
///   shared with [`manage_vector_shutdown_file_command`] and [`remove_vector_shutdown_file_command`],
///   so these can be combined with this command in any order.
/// - Deleting the Pod does not kill a command that is still running: it finishes, and an init
///   container then exits normally. In a main container, `prepare_signal_handlers` exits with
///   status `143` instead of starting the product. The command installs a TERM trap for this
///   unless the script has one.
///   [`COMMON_BASH_TRAP_FUNCTIONS`](crate::utils::COMMON_BASH_TRAP_FUNCTIONS) explains why it is
///   needed.
/// - The shell variables `stackable_tee_pids`, `stackable_wait_for_tee_shell` and
///   `stackable_sigterm_received` and the functions `stackable_wait_for_tee`,
///   `stackable_run_exit_hooks` and `stackable_record_sigterm` are reserved.
/// - A caller that ends with `exec` replaces Bash, so the trap does not run. That is fine for a
///   long-running process, but a short-lived one can lose the end of its output.
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::pod::container::ContainerBuilder,
///     config::fragment,
///     product_logging,
///     product_logging::spec::{ContainerLogConfig, ContainerLogConfigChoice, Logging},
/// };
/// # use stackable_operator::product_logging::spec::default_logging;
/// # use strum::{Display, EnumIter};
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     Init,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
///
/// const STACKABLE_LOG_DIR: &str = "/stackable/log";
///
/// let mut args = Vec::new();
///
/// if let Some(ContainerLogConfig {
///     choice: Some(ContainerLogConfigChoice::Automatic(log_config)),
/// }) = logging.containers.get(&Container::Init)
/// {
///     args.push(product_logging::framework::capture_shell_output(
///         STACKABLE_LOG_DIR,
///         "init",
///         &log_config,
///     ));
/// }
/// args.push("echo Test".into());
///
/// let init_container = ContainerBuilder::with_stackable_defaults("init")
///     .unwrap()
///     .command(vec!["bash".to_string(), "-c".to_string()])
///     .args(vec![args.join(" && ")])
///     .build();
/// ```
pub fn capture_shell_output(
    log_dir: &str,
    container: &str,
    log_config: &AutomaticContainerLogConfig,
) -> String {
    let root_log_level = log_config.root_log_level();
    let console_log_level = cmp::max(
        root_log_level,
        log_config
            .console
            .as_ref()
            .and_then(|console| console.level)
            .unwrap_or_default(),
    );
    let file_log_level = cmp::max(
        root_log_level,
        log_config
            .file
            .as_ref()
            .and_then(|file| file.level)
            .unwrap_or_default(),
    );

    let log_file_dir = format!("{log_dir}/{container}");

    let mut commands = Vec::new();
    let mut uses_tee = false;

    if file_log_level <= LogLevel::ERROR {
        commands.push(format!("mkdir --parents {log_file_dir}"));
    }

    match (
        console_log_level <= LogLevel::INFO,
        file_log_level <= LogLevel::INFO,
    ) {
        (true, true) => {
            let log_file = format!("{log_file_dir}/container.stdout.log");
            commands.push(format!("exec > >(tee {log_file})"));
            commands.push(format!("stackable_tee_pids[{log_file}]=$!"));
            uses_tee = true;
        }
        (true, false) => {}
        (false, true) => commands.push(format!("exec > {log_file_dir}/container.stdout.log")),
        (false, false) => commands.push("exec > /dev/null".into()),
    }

    match (
        console_log_level <= LogLevel::ERROR,
        file_log_level <= LogLevel::ERROR,
    ) {
        (true, true) => {
            let log_file = format!("{log_file_dir}/container.stderr.log");
            commands.push(format!("exec 2> >(tee {log_file} >&2)"));
            // Vector identifies log files by their first line, so two files starting with the
            // same line are shipped as one. Under `bash -x`, this assignment is the first line
            // traced into the stderr log, and the log file path in the key keeps it unique per
            // container.
            commands.push(format!("stackable_tee_pids[{log_file}]=$!"));
            uses_tee = true;
        }
        (true, false) => {}
        (false, true) => commands.push(format!("exec 2> {log_file_dir}/container.stderr.log")),
        (false, false) => commands.push("exec 2> /dev/null".into()),
    }

    if uses_tee {
        commands.push("stackable_wait_for_tee_shell=$BASHPID".into());
        commands.push("trap stackable_run_exit_hooks EXIT".into());
    }

    if commands.is_empty() {
        commands.push(":".into());
    }

    // Bash continues a command list after a trailing `&&`, so the commands can go on separate
    // lines without changing what they do.
    let commands = commands.join(" &&\n    ");

    if uses_tee {
        // The braces make the whole output one command, so a `&&` before or after it covers all
        // of its lines. `declare -g` keeps the array global when a caller runs this command
        // inside a function, because the EXIT trap still needs it after that function returned.
        format!(
            "{{\n{RUN_EXIT_HOOKS_FUNCTION}\n{WAIT_FOR_TEE_FUNCTION}\ndeclare -gA stackable_tee_pids\n{RECORD_SIGTERM}\n{commands}\n}}"
        )
    } else {
        commands
    }
}

/// Create the content of a log4j properties file according to the given log configuration
///
/// # Arguments
///
/// * `log_dir` - Directory where the log files are stored
/// * `log_file` - Name of the active log file; When the file is rolled over then a number is
///   appended.
/// * `max_size_in_mib` - Maximum size of all log files in MiB; This value can be slightly
///   exceeded. The value is set to 2 if the given value is lower (1 MiB for the active log
///   file and 1 MiB for the archived one).
/// * `console_conversion_pattern` - Logback conversion pattern for the console appender
/// * `config` - The logging configuration for the container
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::{configmap::ConfigMapBuilder, meta::ObjectMetaBuilder},
///     config::fragment,
///     product_logging,
///     product_logging::spec::{ContainerLogConfig, ContainerLogConfigChoice, Logging},
/// };
/// # use stackable_operator::product_logging::spec::default_logging;
/// # use strum::{Display, EnumIter};
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     MyProduct,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
///
/// const STACKABLE_LOG_DIR: &str = "/stackable/log";
/// const LOG4J_CONFIG_FILE: &str = "log4j.properties";
/// const MY_PRODUCT_LOG_FILE: &str = "my-product.log4j.xml";
/// const MAX_LOG_FILE_SIZE_IN_MIB: u32 = 10;
/// const CONSOLE_CONVERSION_PATTERN: &str = "%d{ISO8601} %-5p %m%n";
///
/// let mut cm_builder = ConfigMapBuilder::new();
/// cm_builder.metadata(ObjectMetaBuilder::default().build());
///
/// if let Some(ContainerLogConfig {
///     choice: Some(ContainerLogConfigChoice::Automatic(log_config)),
/// }) = logging.containers.get(&Container::MyProduct)
/// {
///     cm_builder.add_data(
///         LOG4J_CONFIG_FILE,
///         product_logging::framework::create_log4j_config(
///             &format!("{STACKABLE_LOG_DIR}/my-product"),
///             MY_PRODUCT_LOG_FILE,
///             MAX_LOG_FILE_SIZE_IN_MIB,
///             CONSOLE_CONVERSION_PATTERN,
///             log_config,
///         ),
///     );
/// }
///
/// cm_builder.build().unwrap();
/// ```
pub fn create_log4j_config(
    log_dir: &str,
    log_file: &str,
    max_size_in_mib: u32,
    console_conversion_pattern: &str,
    config: &AutomaticContainerLogConfig,
) -> String {
    let number_of_archived_log_files = 1;

    let loggers = config
        .loggers
        .iter()
        .filter(|(name, _)| name.as_str() != AutomaticContainerLogConfig::ROOT_LOGGER)
        .fold(String::new(), |mut output, (name, logger_config)| {
            let _ = writeln!(
                output,
                "log4j.logger.{name}={level}",
                name = name.escape_default(),
                level = logger_config.level.to_log4j_literal(),
            );
            output
        });

    format!(
        r"log4j.rootLogger={root_log_level}, CONSOLE, FILE

log4j.appender.CONSOLE=org.apache.log4j.ConsoleAppender
log4j.appender.CONSOLE.Threshold={console_log_level}
log4j.appender.CONSOLE.layout=org.apache.log4j.PatternLayout
log4j.appender.CONSOLE.layout.ConversionPattern={console_conversion_pattern}

log4j.appender.FILE=org.apache.log4j.RollingFileAppender
log4j.appender.FILE.Threshold={file_log_level}
log4j.appender.FILE.File={log_dir}/{log_file}
log4j.appender.FILE.MaxFileSize={max_log_file_size_in_mib}MB
log4j.appender.FILE.MaxBackupIndex={number_of_archived_log_files}
log4j.appender.FILE.layout=org.apache.log4j.xml.XMLLayout

{loggers}",
        max_log_file_size_in_mib =
            cmp::max(1, max_size_in_mib / (1 + number_of_archived_log_files)),
        root_log_level = config.root_log_level().to_log4j_literal(),
        console_log_level = config
            .console
            .as_ref()
            .and_then(|console| console.level)
            .unwrap_or_default()
            .to_log4j_literal(),
        file_log_level = config
            .file
            .as_ref()
            .and_then(|file| file.level)
            .unwrap_or_default()
            .to_log4j_literal(),
    )
}

/// Create the content of a log4j2 properties file according to the given log configuration
///
/// # Arguments
///
/// * `log_dir` - Directory where the log files are stored
/// * `log_file` - Name of the active log file; When the file is rolled over then a number is
///   appended.
/// * `max_size_in_mib` - Maximum size of all log files in MiB; This value can be slightly
///   exceeded. The value is set to 2 if the given value is lower (1 MiB for the active log
///   file and 1 MiB for the archived one).
/// * `console_conversion_pattern` - Log4j2 conversion pattern for the console appender
/// * `config` - The logging configuration for the container
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::{configmap::ConfigMapBuilder, meta::ObjectMetaBuilder},
///     config::fragment,
///     product_logging,
///     product_logging::spec::{ContainerLogConfig, ContainerLogConfigChoice, Logging},
/// };
/// # use stackable_operator::product_logging::spec::default_logging;
/// # use strum::{Display, EnumIter};
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     MyProduct,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
///
/// const STACKABLE_LOG_DIR: &str = "/stackable/log";
/// const LOG4J2_CONFIG_FILE: &str = "log4j2.properties";
/// const MY_PRODUCT_LOG_FILE: &str = "my-product.log4j2.xml";
/// const MAX_LOG_FILE_SIZE_IN_MIB: u32 = 10;
/// const CONSOLE_CONVERSION_PATTERN: &str = "%d{ISO8601} %-5p %m%n";
///
/// let mut cm_builder = ConfigMapBuilder::new();
/// cm_builder.metadata(ObjectMetaBuilder::default().build());
///
/// if let Some(ContainerLogConfig {
///     choice: Some(ContainerLogConfigChoice::Automatic(log_config)),
/// }) = logging.containers.get(&Container::MyProduct)
/// {
///     cm_builder.add_data(
///         LOG4J2_CONFIG_FILE,
///         product_logging::framework::create_log4j2_config(
///             &format!("{STACKABLE_LOG_DIR}/my-product"),
///             MY_PRODUCT_LOG_FILE,
///             MAX_LOG_FILE_SIZE_IN_MIB,
///             CONSOLE_CONVERSION_PATTERN,
///             log_config,
///         ),
///     );
/// }
///
/// cm_builder.build().unwrap();
/// ```
pub fn create_log4j2_config(
    log_dir: &str,
    log_file: &str,
    max_size_in_mib: u32,
    console_conversion_pattern: &str,
    config: &AutomaticContainerLogConfig,
) -> String {
    let number_of_archived_log_files = 1;

    let logger_names = config
        .loggers
        .iter()
        .filter(|(name, _)| name.as_str() != AutomaticContainerLogConfig::ROOT_LOGGER)
        .map(|(name, _)| name.escape_default().to_string())
        .collect::<Vec<String>>()
        .join(", ");
    let loggers = if logger_names.is_empty() {
        String::new()
    } else {
        format!("loggers = {logger_names}")
    };
    let logger_configs = config
        .loggers
        .iter()
        .filter(|(name, _)| name.as_str() != AutomaticContainerLogConfig::ROOT_LOGGER)
        .fold(String::new(), |mut output, (name, logger_config)| {
            let name = name.escape_default();
            let level = logger_config.level.to_log4j_literal();
            let _ = writeln!(output, "logger.{name}.name = {name}");
            let _ = writeln!(output, "logger.{name}.level = {level}");
            output
        });

    format!(
        r"appenders = FILE, CONSOLE

appender.CONSOLE.type = Console
appender.CONSOLE.name = CONSOLE
appender.CONSOLE.target = SYSTEM_ERR
appender.CONSOLE.layout.type = PatternLayout
appender.CONSOLE.layout.pattern = {console_conversion_pattern}
appender.CONSOLE.filter.threshold.type = ThresholdFilter
appender.CONSOLE.filter.threshold.level = {console_log_level}

appender.FILE.type = RollingFile
appender.FILE.name = FILE
appender.FILE.fileName = {log_dir}/{log_file}
appender.FILE.filePattern = {log_dir}/{log_file}.%i
appender.FILE.layout.type = XMLLayout
appender.FILE.policies.type = Policies
appender.FILE.policies.size.type = SizeBasedTriggeringPolicy
appender.FILE.policies.size.size = {max_log_file_size_in_mib}MB
appender.FILE.strategy.type = DefaultRolloverStrategy
appender.FILE.strategy.max = {number_of_archived_log_files}
appender.FILE.filter.threshold.type = ThresholdFilter
appender.FILE.filter.threshold.level = {file_log_level}
{loggers}
{logger_configs}
rootLogger.level={root_log_level}
rootLogger.appenderRefs = CONSOLE, FILE
rootLogger.appenderRef.CONSOLE.ref = CONSOLE
rootLogger.appenderRef.FILE.ref = FILE",
        max_log_file_size_in_mib =
            cmp::max(1, max_size_in_mib / (1 + number_of_archived_log_files)),
        root_log_level = config.root_log_level().to_log4j2_literal(),
        console_log_level = config
            .console
            .as_ref()
            .and_then(|console| console.level)
            .unwrap_or_default()
            .to_log4j2_literal(),
        file_log_level = config
            .file
            .as_ref()
            .and_then(|file| file.level)
            .unwrap_or_default()
            .to_log4j2_literal(),
    )
}

/// Create the content of a logback XML configuration file according to the given log configuration
///
/// # Arguments
///
/// * `log_dir` - Directory where the log files are stored
/// * `log_file` - Name of the active log file; When the file is rolled over then a number is
///   appended.
/// * `max_size_in_mib` - Maximum size of all log files in MiB; This value can be slightly
///   exceeded. The value is set to 2 if the given value is lower (1 MiB for the active log
///   file and 1 MiB for the archived one).
/// * `console_conversion_pattern` - Logback conversion pattern for the console appender
/// * `config` - The logging configuration for the container
/// * `additional_config` - Optional unstructured parameter to add special cases that are not
///   covered in the logging configuration. Must adhere to the inner logback XML schema as
///   shown in the example below. It is not parsed or checked and added as is to the `logback.xml`.
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::{configmap::ConfigMapBuilder, meta::ObjectMetaBuilder},
///     product_logging,
///     product_logging::spec::{ContainerLogConfig, ContainerLogConfigChoice, Logging},
/// };
/// # use stackable_operator::{
/// #     config::fragment,
/// #     product_logging::spec::default_logging,
/// # };
/// # use strum::{Display, EnumIter};
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     MyProduct,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
///
/// const STACKABLE_LOG_DIR: &str = "/stackable/log";
/// const LOGBACK_CONFIG_FILE: &str = "logback.xml";
/// const MY_PRODUCT_LOG_FILE: &str = "my-product.log4j.xml";
/// const MAX_LOG_FILE_SIZE_IN_MIB: u32 = 10;
/// const CONSOLE_CONVERSION_PATTERN: &str = "%d{ISO8601} %-5p %m%n";
/// const ADDITIONAL_CONFIG: &str =
///     "  <logger name=\"foo.logger\" level=\"INFO\" additivity=\"false\"></logger>";
///
/// let mut cm_builder = ConfigMapBuilder::new();
/// cm_builder.metadata(ObjectMetaBuilder::default().build());
///
/// if let Some(ContainerLogConfig {
///     choice: Some(ContainerLogConfigChoice::Automatic(log_config)),
/// }) = logging.containers.get(&Container::MyProduct)
/// {
///     cm_builder.add_data(
///         LOGBACK_CONFIG_FILE,
///         product_logging::framework::create_logback_config(
///             &format!("{STACKABLE_LOG_DIR}/my-product"),
///             MY_PRODUCT_LOG_FILE,
///             MAX_LOG_FILE_SIZE_IN_MIB,
///             CONSOLE_CONVERSION_PATTERN,
///             log_config,
///             Some(ADDITIONAL_CONFIG),
///         ),
///     );
/// }
///
/// cm_builder.build().unwrap();
/// ```
pub fn create_logback_config(
    log_dir: &str,
    log_file: &str,
    max_size_in_mib: u32,
    console_conversion_pattern: &str,
    config: &AutomaticContainerLogConfig,
    additional_config: Option<&str>,
) -> String {
    let number_of_archived_log_files = 1;

    let loggers = config
        .loggers
        .iter()
        .filter(|(name, _)| name.as_str() != AutomaticContainerLogConfig::ROOT_LOGGER)
        .fold(String::new(), |mut output, (name, logger_config)| {
            let _ = writeln!(
                output,
                "  <logger name=\"{name}\" level=\"{level}\" />",
                name = name.escape_default(),
                level = logger_config.level.to_logback_literal(),
            );
            output
        });

    format!(
        r#"<configuration>
  <appender name="CONSOLE" class="ch.qos.logback.core.ConsoleAppender">
    <encoder>
      <pattern>{console_conversion_pattern}</pattern>
    </encoder>
    <filter class="ch.qos.logback.classic.filter.ThresholdFilter">
      <level>{console_log_level}</level>
    </filter>
  </appender>

  <appender name="FILE" class="ch.qos.logback.core.rolling.RollingFileAppender">
    <File>{log_dir}/{log_file}</File>
    <encoder class="ch.qos.logback.core.encoder.LayoutWrappingEncoder">
      <layout class="ch.qos.logback.classic.log4j.XMLLayout" />
    </encoder>
    <filter class="ch.qos.logback.classic.filter.ThresholdFilter">
      <level>{file_log_level}</level>
    </filter>
    <rollingPolicy class="ch.qos.logback.core.rolling.FixedWindowRollingPolicy">
      <minIndex>1</minIndex>
      <maxIndex>{number_of_archived_log_files}</maxIndex>
      <FileNamePattern>{log_dir}/{log_file}.%i</FileNamePattern>
    </rollingPolicy>
    <triggeringPolicy class="ch.qos.logback.core.rolling.SizeBasedTriggeringPolicy">
      <MaxFileSize>{max_log_file_size_in_mib}MB</MaxFileSize>
      <!--
        checkIncrement defines how often file sizes are checked, because
        checking them is a relatively costly operation.
        checkIncrement was introduced in the SizeBasedTriggeringPolicy in
        logback 1.3.6/1.4.6 as an Integer representing milliseconds. In logback
        1.3.12/1.4.12, it was changed to a Duration, also accepting a unit.
        Without a given unit, milliseconds are assumed. The logback manual is
        misleading: In logback 1.5.8, checkIncrement is no longer used for the
        SizeAndTimeBasedFileNamingAndTriggeringPolicy, but it is still used for
        the SizeBasedTriggeringPolicy!
        In prior versions of logback, setting this option has no effect.
      -->
      <checkIncrement>5000</checkIncrement>
    </triggeringPolicy>
  </appender>

{loggers}
{additional_config}
  <root level="{root_log_level}">
    <appender-ref ref="CONSOLE" />
    <appender-ref ref="FILE" />
  </root>
</configuration>
"#,
        max_log_file_size_in_mib =
            cmp::max(1, max_size_in_mib / (1 + number_of_archived_log_files)),
        root_log_level = config.root_log_level().to_logback_literal(),
        console_log_level = config
            .console
            .as_ref()
            .and_then(|console| console.level)
            .unwrap_or_default()
            .to_logback_literal(),
        file_log_level = config
            .file
            .as_ref()
            .and_then(|file| file.level)
            .unwrap_or_default()
            .to_logback_literal(),
        additional_config = additional_config.unwrap_or("")
    )
}

/// Create the content of a Vector configuration file in YAML format according to the given log
/// configuration
///
/// # Example
///
/// ```
/// use stackable_operator::{
///     builder::{configmap::ConfigMapBuilder, meta::ObjectMetaBuilder},
///     product_logging,
///     product_logging::spec::{ContainerLogConfig, ContainerLogConfigChoice, Logging},
/// };
/// # use stackable_operator::{
/// #     config::fragment,
/// #     k8s_openapi::api::core::v1::Pod,
/// #     kube::runtime::reflector::ObjectRef,
/// #     product_logging::spec::default_logging,
/// #     role_utils::RoleGroupRef,
/// # };
/// # use strum::{Display, EnumIter};
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     Vector,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
/// # let role_group = RoleGroupRef {
/// #     cluster: ObjectRef::<Pod>::new("test-cluster"),
/// #     role: "role".into(),
/// #     role_group: "role-group".into(),
/// # };
///
/// let mut cm_builder = ConfigMapBuilder::new();
/// cm_builder.metadata(ObjectMetaBuilder::default().build());
///
/// let vector_log_config = if let Some(ContainerLogConfig {
///     choice: Some(ContainerLogConfigChoice::Automatic(log_config)),
/// }) = logging.containers.get(&Container::Vector)
/// {
///     Some(log_config)
/// } else {
///     None
/// };
///
/// if logging.enable_vector_agent {
///     cm_builder.add_data(
///         product_logging::framework::VECTOR_CONFIG_FILE,
///         product_logging::framework::create_vector_config(&role_group, vector_log_config),
///     );
/// }
///
/// cm_builder.build().unwrap();
/// ```
pub fn create_vector_config<T>(
    role_group: &RoleGroupRef<T>,
    config: Option<&AutomaticContainerLogConfig>,
) -> String
where
    T: Resource,
{
    let vector_log_level = config
        .and_then(|config| config.file.as_ref())
        .and_then(|file| file.level)
        .unwrap_or_default();

    let vector_log_level_filter_expression = match vector_log_level {
        LogLevel::TRACE => "true",
        LogLevel::DEBUG => r#".metadata.level != "TRACE""#,
        LogLevel::INFO => r#"!includes(["TRACE", "DEBUG"], .metadata.level)"#,
        LogLevel::WARN => r#"!includes(["TRACE", "DEBUG", "INFO"], .metadata.level)"#,
        LogLevel::ERROR => r#"!includes(["TRACE", "DEBUG", "INFO", "WARN"], .metadata.level)"#,
        LogLevel::FATAL | LogLevel::NONE => "false",
    };

    format!(
        r#"data_dir: {STACKABLE_LOG_DIR}/{VECTOR_STATE_DIR}

log_schema:
  host_key: pod

sources:
  vector:
    type: internal_logs

  files_stdout:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.stdout.log

  files_stderr:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.stderr.log

  files_log4j:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.log4j.xml
    line_delimiter: "\r\n"
    multiline:
      mode: halt_before
      start_pattern: ^<log4j:event
      condition_pattern: ^<log4j:event
      timeout_ms: 1000

  files_log4j2:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.log4j2.xml
    line_delimiter: "\r\n"

  files_py:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.py.json

  files_airlift:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.airlift.json

  files_tracing_rs:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/*/*.tracing-rs.json

  files_opa_json:
    type: file
    include:
      - {STACKABLE_LOG_DIR}/opa/current
      - {STACKABLE_LOG_DIR}/opa/test

transforms:
  processed_files_tracing_rs:
    inputs:
      - files_tracing_rs
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      parsed_event, err = parse_json(raw_message)
      if err != null {{
        error = "JSON not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else if !is_object(parsed_event) {{
        error = "Parsed event is not a JSON object."
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        event = object!(parsed_event)

        timestamp_string, err = string(event.timestamp)
        if err == null {{
          parsed_timestamp, err = parse_timestamp(timestamp_string, "%+")
          if err == null {{
            .timestamp = parsed_timestamp
          }} else {{
            .errors = push(.errors, "Timestamp not parsable, trying current time instead: " + err)
          }}
        }}

        .logger, err = string(event.target)
        if err != null || is_empty(.logger) {{
          .errors = push(.errors, "Logger/target not found.")
        }}

        level, err = string(event.level)
        if err != null {{
          .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
        }} else if !includes(["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"], upcase(level)) {{
          .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
        }} else {{
          .level = upcase(level)
        }}

        fields, err = object(event.fields)
        if err != null {{
          .errors = push(.errors, "Fields are not an object.")
        }}

        .message, err = string(fields.message)
        if err != null || is_empty(.message) {{
          .errors = push(.errors, "Message not found.")
        }}

        del(fields.message)

        other_fields = encode_key_value(fields, field_delimiter: "\n")
        .message = join!(compact([.message, other_fields]), "\n\n")
      }}

  processed_files_opa_json:
    inputs:
      - files_opa_json
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      parsed_event, err = parse_json(raw_message)
      if err != null {{
        error = "JSON not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else if !is_object(parsed_event) {{
        error = "Parsed event is not a JSON object."
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        event = object!(parsed_event)

        property_timestamp_valid = false
        timestamp_string, err = string(event.timestamp)
        if err == null {{
          parsed_timestamp, err = parse_timestamp(timestamp_string, "%Y-%m-%dT%H:%M:%S.%fZ")
          if err == null {{
            .timestamp = parsed_timestamp
            property_timestamp_valid = true
          }} else {{
            .errors = push(.errors, "Timestamp not parsable, trying property time instead: " + err)
          }}
        }}
        if !property_timestamp_valid {{
          time_string, err = string(event.time)
          if err == null {{
            parsed_timestamp, err = parse_timestamp(time_string, "%Y-%m-%dT%H:%M:%SZ")
            if err == null {{
              .timestamp = parsed_timestamp
            }} else {{
              .errors = push(.errors, "Time not parsable, using current time instead: " + err)
            }}
          }} else {{
            .errors = push(.errors, "Time not found, using current time instead.")
          }}
        }}

        .logger, err = string(event.logger)
        if err != null || is_empty(.logger) {{
          .errors = push(.errors, "Logger not found.")
        }}

        level, err = string(event.level)
        if err != null {{
          .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
        }} else if !includes(["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"], upcase(level)) {{
          .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
        }} else {{
          .level = upcase(level)
        }}

        .message, err = string(event.msg)
        if err != null || is_empty(.message) {{
          .errors = push(.errors, "Message not found.")
        }}

        del(event.time)
        del(event.timestamp)
        del(event.level)
        del(event.msg)

        other_fields = encode_key_value(event, field_delimiter: "\n")
        .message = join!(compact([.message, other_fields]), "\n\n")
      }}

  processed_files_stdout:
    inputs:
      - files_stdout
    type: remap
    source: |
      .logger = "ROOT"
      .level = "INFO"

  processed_files_stderr:
    inputs:
      - files_stderr
    type: remap
    source: |
      .logger = "ROOT"
      .level = "ERROR"

  processed_files_log4j:
    inputs:
      - files_log4j
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      # Wrap the event so that the log4j namespace is defined when parsing the event
      wrapped_xml_event = "<root xmlns:log4j=\"http://jakarta.apache.org/log4j/\">" + raw_message + "</root>"
      parsed_event, err = parse_xml(wrapped_xml_event)
      if err != null {{
        error = "XML not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        root = object!(parsed_event.root)
        if !is_object(root.event) {{
          error = "Parsed event contains no \"event\" tag."
          .errors = push(.errors, error)
          log(error, level: "warn")
          .message = raw_message
        }} else {{
          if keys(root) != ["event"] {{
            .errors = push(.errors, "Parsed event contains multiple tags: " + join!(keys(root), ", "))
          }}
          event = object!(root.event)

          epoch_milliseconds, err = to_int(event.@timestamp)
          if err == null && epoch_milliseconds != 0 {{
            converted_timestamp, err = from_unix_timestamp(epoch_milliseconds, "milliseconds")
            if err == null {{
              .timestamp = converted_timestamp
            }} else {{
              .errors = push(.errors, "Time not parsable, using current time instead: " + err)
            }}
          }} else {{
            .errors = push(.errors, "Timestamp not found, using current time instead.")
          }}

          .logger, err = string(event.@logger)
          if err != null || is_empty(.logger) {{
            .errors = push(.errors, "Logger not found.")
          }}

          level, err = string(event.@level)
          if err != null {{
            .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
          }} else if !includes(["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"], level) {{
            .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
          }} else {{
            .level = level
          }}

          message, err = string(event.message)
          if err != null || is_empty(message) {{
            .errors = push(.errors, "Message not found.")
          }}
          throwable = string(event.throwable) ?? ""
          .message = join!(compact([message, throwable]), "\n")
        }}
      }}

  processed_files_log4j2:
    inputs:
      - files_log4j2
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      event = {{}}
      parsed_event, err = parse_xml(raw_message)
      if err != null {{
        error = "XML not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        if !is_object(parsed_event.Event) {{
          error = "Parsed event contains no \"Event\" tag."
          .errors = push(.errors, error)
          log(error, level: "warn")
          .message = raw_message
        }} else {{
          event = object!(parsed_event.Event)

          tag_instant_valid = false
          instant, err = object(event.Instant)
          if err == null {{
            epoch_nanoseconds, err = to_int(instant.@epochSecond) * 1_000_000_000 + to_int(instant.@nanoOfSecond)
            if err == null && epoch_nanoseconds != 0 {{
              converted_timestamp, err = from_unix_timestamp(epoch_nanoseconds, "nanoseconds")
              if err == null {{
                .timestamp = converted_timestamp
                tag_instant_valid = true
              }} else {{
                .errors = push(.errors, "Instant invalid, trying property timeMillis instead: " + err)
              }}
            }} else {{
              .errors = push(.errors, "Instant invalid, trying property timeMillis instead: " + err)
            }}
          }}
          if !tag_instant_valid {{
            epoch_milliseconds, err = to_int(event.@timeMillis)
            if err == null && epoch_milliseconds != 0 {{
              converted_timestamp, err = from_unix_timestamp(epoch_milliseconds, "milliseconds")
              if err == null {{
                .timestamp = converted_timestamp
              }} else {{
                .errors = push(.errors, "timeMillis not parsable, using current time instead: " + err)
              }}
            }} else {{
              .errors = push(.errors, "timeMillis not parsable, using current time instead: " + err)
            }}
          }}

          .logger, err = string(event.@loggerName)
          if err != null || is_empty(.logger) {{
            .errors = push(.errors, "Logger not found.")
          }}

          level, err = string(event.@level)
          if err != null {{
            .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
          }} else if !includes(["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"], level) {{
            .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
          }} else {{
            .level = level
          }}

          exception = null
          thrown = event.Thrown
          if is_object(thrown) {{
            exception = "Exception"
            thread, err = string(event.@thread)
            if err == null && !is_empty(thread) {{
              exception = exception + " in thread \"" + thread + "\""
            }}
            thrown_name, err = string(thrown.@name)
            if err == null && !is_empty(exception) {{
              exception = exception + " " + thrown_name
            }}
            message = string(thrown.@localizedMessage) ??
              string(thrown.@message) ??
              ""
            if !is_empty(message) {{
              exception = exception + ": " + message
            }}
            stacktrace_items = array(thrown.ExtendedStackTrace.ExtendedStackTraceItem) ?? []
            stacktrace = ""
            for_each(stacktrace_items) -> |_index, value| {{
              stacktrace = stacktrace + "        "
              class = string(value.@class) ?? ""
              method = string(value.@method) ?? ""
              if !is_empty(class) && !is_empty(method) {{
                stacktrace = stacktrace + "at " + class + "." + method
              }}
              file = string(value.@file) ?? ""
              line = string(value.@line) ?? ""
              if !is_empty(file) && !is_empty(line) {{
                stacktrace = stacktrace + "(" + file + ":" + line + ")"
              }}
              exact = to_bool(value.@exact) ?? false
              location = string(value.@location) ?? ""
              version = string(value.@version) ?? ""
              if !is_empty(location) && !is_empty(version) {{
                stacktrace = stacktrace + " "
                if !exact {{
                  stacktrace = stacktrace + "~"
                }}
                stacktrace = stacktrace + "[" + location + ":" + version + "]"
              }}
              stacktrace = stacktrace + "\n"
            }}
            if stacktrace != "" {{
              exception = exception + "\n" + stacktrace
            }}
          }}

          message, err = string(event.Message)
          if err != null || is_empty(message) {{
            message = null
            .errors = push(.errors, "Message not found.")
          }}
          .message = join!(compact([message, exception]), "\n")
        }}
      }}

  processed_files_py:
    inputs:
      - files_py
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      parsed_event, err = parse_json(raw_message)
      if err != null {{
        error = "JSON not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else if !is_object(parsed_event) {{
        error = "Parsed event is not a JSON object."
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        event = object!(parsed_event)

        asctime, err = string(event.asctime)
        if err == null {{
          parsed_timestamp, err = parse_timestamp(asctime, "%F %T,%3f")
          if err == null {{
            .timestamp = parsed_timestamp
          }} else {{
            .errors = push(.errors, "Timestamp not parsable, using current time instead: "+ err)
          }}
        }} else {{
          .errors = push(.errors, "Timestamp not found, using current time instead.")
        }}

        .logger, err = string(event.name)
        if err != null || is_empty(.logger) {{
          .errors = push(.errors, "Logger not found.")
        }}

        level, err = string(event.levelname)
        if err != null {{
          .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
        }} else if level == "DEBUG" {{
          .level = "DEBUG"
        }} else if level == "INFO" {{
          .level = "INFO"
        }} else if level == "WARNING" {{
          .level = "WARN"
        }} else if level == "ERROR" {{
          .level = "ERROR"
        }} else if level == "CRITICAL" {{
          .level = "FATAL"
        }} else {{
          .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
        }}

        .message, err = string(event.message)
        if err != null || is_empty(.message) {{
          .errors = push(.errors, "Message not found.")
        }}
      }}

  processed_files_airlift:
    inputs:
      - files_airlift
    type: remap
    source: |
      raw_message = string!(.message)

      .timestamp = now()
      .logger = ""
      .level = "INFO"
      .message = ""
      .errors = []

      parsed_event, err = parse_json(raw_message)
      if err != null {{
        error = "JSON not parsable: " + err
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else if !is_object(parsed_event) {{
        error = "Parsed event is not a JSON object."
        .errors = push(.errors, error)
        log(error, level: "warn")
        .message = raw_message
      }} else {{
        event = object!(parsed_event)

        timestamp_string, err = string(event.timestamp)
        if err == null {{
          parsed_timestamp, err = parse_timestamp(timestamp_string, "%Y-%m-%dT%H:%M:%S.%fZ")
          if err == null {{
            .timestamp = parsed_timestamp
          }} else {{
            .errors = push(.errors, "Timestamp not parsable, using current time instead: " + err)
          }}
        }} else {{
          .errors = push(.errors, "Timestamp not found, using current time instead.")
        }}

        .logger, err = string(event.logger)
        if err != null || is_empty(.logger) {{
          .errors = push(.errors, "Logger not found.")
        }}

        level, err = string(event.level)
        if err != null {{
          .errors = push(.errors, "Level not found, using \"" + .level + "\" instead.")
        }} else if !includes(["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"], level) {{
          .errors = push(.errors, "Level \"" + level + "\" unknown, using \"" + .level + "\" instead.")
        }} else {{
          .level = level
        }}

        .thread = string(parsed_event.thread) ?? null

        .message, err = string(event.message)
        if err != null || is_empty(.message) {{
          .errors = push(.errors, "Message not found.")
        }}
        stacktrace = string(event.stackTrace) ?? ""
        .message = join!(compact([.message, stacktrace]), "\n\n")
      }}

  extended_logs_files:
    inputs:
      - processed_files_*
    type: remap
    source: |
      del(.source_type)
      if .errors == [] {{
        del(.errors)
      }}
      . |= parse_regex!(.file, r'^{STACKABLE_LOG_DIR}/(?P<container>.*?)/(?P<file>.*?)$')

  filtered_logs_vector:
    inputs:
      - vector
    type: filter
    condition: '{vector_log_level_filter_expression}'

  extended_logs_vector:
    inputs:
      - filtered_logs_vector
    type: remap
    source: |
      .container = "vector"
      .level = .metadata.level
      .logger = .metadata.module_path
      if exists(.file) {{ .processed_file = del(.file) }}
      del(.metadata)
      del(.pid)
      del(.source_type)

  extended_logs:
    inputs:
      - extended_logs_*
    type: remap
    source: |
      .namespace = "{namespace}"
      .cluster = "{cluster_name}"
      .role = "{role_name}"
      .roleGroup = "{role_group_name}"

sinks:
  aggregator:
    inputs:
      - extended_logs
    type: vector
    address: ${VECTOR_AGGREGATOR_ENV_NAME}
"#,
        namespace = role_group.cluster.namespace.clone().unwrap_or_default(),
        cluster_name = role_group.cluster.name,
        role_name = role_group.role,
        role_group_name = role_group.role_group
    )
}

/// Create the specification of the Vector log agent container.
///
/// The vector process is not running as PID 1, so a Kubernetes SIGTERM will be have no effect.
/// Instead, the vector process can be shut down by creating a file below {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR},
/// e.g. {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE}. This way logs from the products will always be shipped,
/// as the vector container will be the last one to terminate. A specific container must be chosen, which has the responsibility
/// to create a file after it has properly shut down. It should be the one taking the longest to shut down.
/// E.g. for hdfs the lifetime of vector will be bound to the datanode container and not to the zkfc container.
/// We *could* have different shutdown trigger files for all application containers and wait for all containers
/// to terminate, but that seems rather complicated and will be added once needed. Additionally, you should remove
/// the shutdown marker file on startup of the application, as the application container can crash for any reason
/// and get restarted. If you don't remove the shutdown file on startup, the vector container will crashloop forever,
/// as it will start and shut down immediately after!
///
/// ```
/// use stackable_operator::{
///     builder::{
///         meta::ObjectMetaBuilder,
///         pod::{container::ContainerBuilder, resources::ResourceRequirementsBuilder, PodBuilder},
///     },
///     product_logging::{self, framework::manage_vector_shutdown_file_command},
///     utils::COMMON_BASH_TRAP_FUNCTIONS,
/// };
/// use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
/// # use stackable_operator::{
/// #     commons::product_image_selection::ResolvedProductImage,
/// #     config::fragment,
/// #     product_logging::spec::{default_logging, Logging},
/// # };
/// # use strum::{Display, EnumIter};
/// #
/// # pub const STACKABLE_LOG_DIR: &str = "/stackable/log";
/// #
/// # #[derive(Clone, Display, Eq, EnumIter, Ord, PartialEq, PartialOrd)]
/// # pub enum Container {
/// #     Vector,
/// # }
/// #
/// # let logging = fragment::validate::<Logging<Container>>(default_logging()).unwrap();
///
/// # let resolved_product_image = ResolvedProductImage {
/// #     product_version: "1.0.0".into(),
/// #     app_version_label_value: "1.0.0".parse().expect("static app version label is always valid"),
/// #     image: "oci.stackable.tech/sdp/my-product:1.0.0-stackable1.0.0".into(),
/// #     image_pull_policy: "Always".into(),
/// #     pull_secrets: None,
/// # };
/// # let vector_aggregator_config_map_name = "vector-aggregator-discovery";
///
/// let mut pod_builder = PodBuilder::new();
/// pod_builder.metadata(ObjectMetaBuilder::default().build());
///
/// let resources = ResourceRequirementsBuilder::new()
///     .with_cpu_request("1")
///     .with_cpu_limit("1")
///     .with_memory_request("1Gi")
///     .with_memory_limit("1Gi")
///     .build();
///
/// pod_builder.add_container(
///     ContainerBuilder::with_stackable_defaults("application")
///         .unwrap()
///         .image_from_product_image(&resolved_product_image)
///         .args(vec![format!(
///             "\
/// {COMMON_BASH_TRAP_FUNCTIONS}
/// {manage_vector_shutdown_file_command}
/// prepare_signal_handlers
/// my-application start &
/// wait_for_termination $!
/// ",
///             manage_vector_shutdown_file_command =
///                 manage_vector_shutdown_file_command(STACKABLE_LOG_DIR),
///         )])
///         .build(),
/// );
///
/// if logging.enable_vector_agent {
///     pod_builder.add_container(product_logging::framework::vector_container(
///         &resolved_product_image,
///         "config",
///         "log",
///         logging.containers.get(&Container::Vector),
///         resources,
///         vector_aggregator_config_map_name,
///     ).unwrap());
/// }
///
/// pod_builder.build().unwrap();
/// ```
pub fn vector_container(
    image: &ResolvedProductImage,
    config_volume_name: &str,
    log_volume_name: &str,
    log_config: Option<&ContainerLogConfig>,
    resources: ResourceRequirements,
    vector_aggregator_config_map_name: &str,
) -> Result<Container, LoggingError> {
    let log_level = if let Some(ContainerLogConfig {
        choice: Some(ContainerLogConfigChoice::Automatic(automatic_log_config)),
    }) = log_config
    {
        automatic_log_config.root_log_level()
    } else {
        LogLevel::INFO
    };

    Ok(ContainerBuilder::with_stackable_defaults("vector")
        .context(CreateContainerSnafu)?
        .image_from_product_image(image)
        .command(vec![
            "/bin/bash".to_string(),
            "-x".to_string(),
            "-euo".to_string(),
            "pipefail".to_string(),
            "-c".to_string(),
        ])
        // The following code is an alternative approach which can get SIGTERM terminated as well as via writing a file.
        // It is left in here, as it needed some effort to get it right and can be helpful in the future.
        // bash -c 'sleep 1 && if [ ! -f \"{STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE}\" ]; then mkdir -p {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR} && inotifywait -qq --event create {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR}; fi && kill 1' &
        // exec vector --config {STACKABLE_CONFIG_DIR}/{VECTOR_CONFIG_FILE}
        .args(vec![format!(
            "\
mkdir --parents {STACKABLE_LOG_DIR}/{VECTOR_STATE_DIR}
# Vector will ignore SIGTERM (as PID != 1) and must be shut down by writing a shutdown trigger file
vector --config {STACKABLE_CONFIG_DIR}/{VECTOR_CONFIG_FILE} & vector_pid=$!
if [ ! -f \"{STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE}\" ]; then
  mkdir -p {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR} && \
  inotifywait -qq --event create {STACKABLE_LOG_DIR}/{VECTOR_LOG_DIR}; \
fi
sleep 1
kill $vector_pid
"
        )])
        .add_env_var("VECTOR_LOG", log_level.to_vector_literal())
        .add_env_var_from_config_map(
            VECTOR_AGGREGATOR_ENV_NAME,
            vector_aggregator_config_map_name,
            VECTOR_AGGREGATOR_CM_KEY,
        )
        .add_volume_mount(config_volume_name, STACKABLE_CONFIG_DIR)
        .context(AddVolumeMountsSnafu)?
        .add_volume_mount(log_volume_name, STACKABLE_LOG_DIR)
        .context(AddVolumeMountsSnafu)?
        .resources(resources)
        .build())
}

/// Command to create a shutdown file for the vector container.
/// Please delete it before starting your application using [`manage_vector_shutdown_file_command`],
/// which also creates it again when the script exits.
///
/// # Example
///
/// ```
/// use stackable_operator::{builder::pod::container::ContainerBuilder, product_logging};
///
/// const STACKABLE_LOG_DIR: &str = "/stackable/log";
///
/// let args = vec![
///     product_logging::framework::manage_vector_shutdown_file_command(STACKABLE_LOG_DIR),
///     "echo Perform some tasks ...".into(),
///     product_logging::framework::create_vector_shutdown_file_command(STACKABLE_LOG_DIR),
/// ];
///
/// let container = ContainerBuilder::with_stackable_defaults("init")
///     .unwrap()
///     .image("oci.stackable.tech/sdp/my-product:1.0.0-stackable1.0.0")
///     .command(vec!["bash".to_string(), "-c".to_string()])
///     .args(vec![args.join(" && ")])
///     .add_volume_mount("log", STACKABLE_LOG_DIR)
///     .unwrap()
///     .build();
/// ```
pub fn create_vector_shutdown_file_command(stackable_log_dir: &str) -> String {
    format!(
        "mkdir -p {stackable_log_dir}/{VECTOR_LOG_DIR} && \
touch {stackable_log_dir}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE}"
    )
}

/// Use this command to bind the lifetime of the Vector container to the script that runs your
/// application. Execute it before starting your application.
///
/// The command removes the shutdown file (if it exists) created by
/// [`create_vector_shutdown_file_command`] and installs an `EXIT` trap which creates the shutdown
/// file again, so the Vector container is shut down however the script ends: after a regular
/// exit, after `set -e` aborts the script because `wait_for_termination` returned the non-zero
/// exit status of the application, or after an explicit `exit`. The exit status of the script is
/// not changed by the trap. A trailing [`create_vector_shutdown_file_command`] is therefore not
/// needed.
///
/// Deleting the Pod does not kill a command that is still running before
/// `prepare_signal_handlers`, such as a database migration. The command finishes, and
/// `prepare_signal_handlers` then exits with status `143` instead of starting the product. The
/// command installs a TERM trap for this unless the script has one.
/// [`COMMON_BASH_TRAP_FUNCTIONS`](crate::utils::COMMON_BASH_TRAP_FUNCTIONS) explains why it is
/// needed.
///
/// The command must be executed in the top-level shell of the script which owns the lifetime of
/// the Vector container. In a subshell, the trap would fire when the subshell exits and shut down
/// Vector too early. The script must not install another `EXIT` trap, because it would replace
/// this one. The trap is shared with [`capture_shell_output`], so both can be combined in one
/// script in any order. The shell variables `stackable_vector_shutdown_shell` and
/// `stackable_sigterm_received` and the functions `stackable_create_vector_shutdown_file`,
/// `stackable_run_exit_hooks` and `stackable_record_sigterm` are reserved.
pub fn manage_vector_shutdown_file_command(stackable_log_dir: &str) -> String {
    formatdoc! {"
        {{
        {RUN_EXIT_HOOKS_FUNCTION}
        stackable_create_vector_shutdown_file() {{
            {create_shutdown_file_command}
        }}
        {RECORD_SIGTERM}
        rm -f {stackable_log_dir}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE} &&
            stackable_vector_shutdown_shell=$BASHPID &&
            trap stackable_run_exit_hooks EXIT
        }}",
        create_shutdown_file_command = create_vector_shutdown_file_command(stackable_log_dir),
    }
}

/// Alias of [`manage_vector_shutdown_file_command`], including its `EXIT` trap.
#[deprecated(
    note = "renamed to stackable_operator::product_logging::framework::manage_vector_shutdown_file_command",
    since = "0.123.0"
)]
pub fn remove_vector_shutdown_file_command(stackable_log_dir: &str) -> String {
    manage_vector_shutdown_file_command(stackable_log_dir)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use indoc::{formatdoc, indoc};
    use rstest::rstest;

    use super::*;
    use crate::{
        product_logging::spec::{AppenderConfig, LoggerConfig},
        utils::{COMMON_BASH_TRAP_FUNCTIONS, bash::run_container_script},
    };

    /// Runs the given application commands like a product container does and returns the exit
    /// status of the script and whether the Vector shutdown file exists afterwards.
    ///
    /// With `trailing_create_command`, the script ends with an explicit
    /// [`create_vector_shutdown_file_command`] like operator scripts written before the `EXIT`
    /// trap existed.
    fn run_application_script(
        application_commands: &str,
        trailing_create_command: bool,
    ) -> (i32, bool) {
        let stackable_log_dir =
            tempfile::tempdir().expect("a temporary directory should be creatable");
        let stackable_log_dir_path = stackable_log_dir
            .path()
            .to_str()
            .expect("the temporary directory path should be valid UTF-8");

        let trailing_commands = if trailing_create_command {
            create_vector_shutdown_file_command(stackable_log_dir_path)
        } else {
            String::new()
        };
        let script = formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            {manage_vector_shutdown_file_command}
            prepare_signal_handlers
            {application_commands}
            {trailing_commands}",
            manage_vector_shutdown_file_command =
                manage_vector_shutdown_file_command(stackable_log_dir_path),
        };

        let (exit_code, _) = run_container_script(&script);
        let shutdown_file_exists = stackable_log_dir
            .path()
            .join(VECTOR_LOG_DIR)
            .join(SHUTDOWN_FILE)
            .exists();

        (exit_code, shutdown_file_exists)
    }

    #[rstest]
    #[case::application_crashes(
        indoc! {"
            bash -c 'exit 42' &
            wait_for_termination $!
        "},
        42
    )]
    #[case::application_exits_successfully(
        indoc! {"
            bash -c 'exit 0' &
            wait_for_termination $!
        "},
        0
    )]
    #[case::application_is_killed(
        indoc! {"
            bash -c 'kill -KILL $$' &
            wait_for_termination $!
        "},
        137
    )]
    #[case::application_shuts_down_with_failure_on_sigterm(
        indoc! {"
            bash -c 'trap \"exit 143\" TERM; sleep 10 >/dev/null 2>&1 & wait $!' &
            application_pid=$!
            (sleep 0.2; kill -TERM $$) &
            wait_for_termination $application_pid
        "},
        143
    )]
    #[case::application_shuts_down_successfully_on_sigterm(
        indoc! {"
            bash -c 'trap \"exit 0\" TERM; sleep 10 >/dev/null 2>&1 & wait $!' &
            application_pid=$!
            (sleep 0.2; kill -TERM $$) &
            wait_for_termination $application_pid
        "},
        0
    )]
    fn vector_shutdown_file_is_created_on_every_exit(
        #[case] application_commands: &str,
        #[case] expected_exit_code: i32,
        #[values(false, true)] trailing_create_command: bool,
    ) {
        let (exit_code, shutdown_file_exists) =
            run_application_script(application_commands, trailing_create_command);

        assert_eq!(expected_exit_code, exit_code);
        assert!(shutdown_file_exists);
    }

    #[rstest]
    #[case("0Mi", &[])]
    #[case("3Mi", &["1Mi"])]
    #[case("5Mi", &["1.5Mi"])]
    #[case("1Mi", &["100Ki"])]
    #[case("3076Mi", &["1Ki", "1Mi", "1Gi"])]
    fn log_volume_size_limit(
        #[case] expected_log_volume_size_limit: &str,
        #[case] max_log_files_sizes: &[&str],
    ) {
        let input = max_log_files_sizes
            .iter()
            .map(|v| MemoryQuantity::try_from(Quantity(v.to_string())).unwrap())
            .collect::<Vec<_>>();
        let calculated_log_volume_size_limit = calculate_log_volume_size_limit(&input);
        assert_eq!(
            Quantity(expected_log_volume_size_limit.to_string()),
            calculated_log_volume_size_limit
        );
    }

    fn shell_log_config(
        console_level: LogLevel,
        file_level: LogLevel,
    ) -> AutomaticContainerLogConfig {
        AutomaticContainerLogConfig {
            loggers: BTreeMap::from([(
                AutomaticContainerLogConfig::ROOT_LOGGER.to_string(),
                LoggerConfig {
                    level: LogLevel::TRACE,
                },
            )]),
            console: Some(AppenderConfig {
                level: Some(console_level),
            }),
            file: Some(AppenderConfig {
                level: Some(file_level),
            }),
        }
    }

    #[rstest]
    #[case::console_and_file(
        LogLevel::INFO,
        LogLevel::INFO,
        indoc! {"
            {
            stackable_run_exit_hooks() {
                if [[ ${stackable_wait_for_tee_shell-} == \"$BASHPID\" ]]; then
                    stackable_wait_for_tee
                fi
                if [[ ${stackable_vector_shutdown_shell-} == \"$BASHPID\" ]]; then
                    stackable_create_vector_shutdown_file
                fi
            }
            stackable_wait_for_tee() {
                exec > /dev/null 2>&1
                set +e
                { sleep 5; kill \"${stackable_tee_pids[@]}\"; } &
                wait \"${stackable_tee_pids[@]}\"
                kill $!
            }
            declare -gA stackable_tee_pids
            stackable_record_sigterm() {
                stackable_sigterm_received=1
            }
            [[ -n $(trap -p TERM) ]] || trap stackable_record_sigterm TERM
            mkdir --parents /log/test &&
                exec > >(tee /log/test/container.stdout.log) &&
                stackable_tee_pids[/log/test/container.stdout.log]=$! &&
                exec 2> >(tee /log/test/container.stderr.log >&2) &&
                stackable_tee_pids[/log/test/container.stderr.log]=$! &&
                stackable_wait_for_tee_shell=$BASHPID &&
                trap stackable_run_exit_hooks EXIT
            }"}
    )]
    #[case::console_and_file_only_for_errors(
        LogLevel::INFO,
        LogLevel::ERROR,
        indoc! {"
            {
            stackable_run_exit_hooks() {
                if [[ ${stackable_wait_for_tee_shell-} == \"$BASHPID\" ]]; then
                    stackable_wait_for_tee
                fi
                if [[ ${stackable_vector_shutdown_shell-} == \"$BASHPID\" ]]; then
                    stackable_create_vector_shutdown_file
                fi
            }
            stackable_wait_for_tee() {
                exec > /dev/null 2>&1
                set +e
                { sleep 5; kill \"${stackable_tee_pids[@]}\"; } &
                wait \"${stackable_tee_pids[@]}\"
                kill $!
            }
            declare -gA stackable_tee_pids
            stackable_record_sigterm() {
                stackable_sigterm_received=1
            }
            [[ -n $(trap -p TERM) ]] || trap stackable_record_sigterm TERM
            mkdir --parents /log/test &&
                exec 2> >(tee /log/test/container.stderr.log >&2) &&
                stackable_tee_pids[/log/test/container.stderr.log]=$! &&
                stackable_wait_for_tee_shell=$BASHPID &&
                trap stackable_run_exit_hooks EXIT
            }"}
    )]
    #[case::file_only(
        LogLevel::NONE,
        LogLevel::INFO,
        indoc! {"
            mkdir --parents /log/test &&
                exec > /log/test/container.stdout.log &&
                exec 2> /log/test/container.stderr.log"}
    )]
    #[case::console_only(LogLevel::INFO, LogLevel::NONE, ":")]
    #[case::neither(
        LogLevel::NONE,
        LogLevel::NONE,
        "exec > /dev/null &&\n    exec 2> /dev/null"
    )]
    fn capture_shell_output_command(
        #[case] console_level: LogLevel,
        #[case] file_level: LogLevel,
        #[case] expected_command: &str,
    ) {
        let command =
            capture_shell_output("/log", "test", &shell_log_config(console_level, file_level));

        assert_eq!(expected_command, command);
    }

    struct CapturedRun {
        status: std::process::ExitStatus,
        duration: std::time::Duration,
        stdout_log: String,
        stderr_log: String,
    }

    /// Runs the script that `build_script` builds around the output capturing command in a new
    /// Bash process and returns the log files as they are at the moment Bash has exited.
    fn run_captured(
        bash_options: &[&str],
        build_script: impl FnOnce(&str) -> String,
    ) -> CapturedRun {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8");
        let capture = capture_shell_output(
            log_dir_path,
            "test",
            &shell_log_config(LogLevel::INFO, LogLevel::INFO),
        );

        let start = std::time::Instant::now();
        // The console output is discarded, so that a background process of the script cannot
        // keep this process waiting for EOF.
        let status = std::process::Command::new("bash")
            .args(bash_options)
            .args(["-c", &build_script(&capture)])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("bash can be started");
        let duration = start.elapsed();

        let read_log = |name: &str| {
            std::fs::read_to_string(log_dir.path().join("test").join(name)).unwrap_or_default()
        };

        CapturedRun {
            status,
            duration,
            stdout_log: read_log("container.stdout.log"),
            stderr_log: read_log("container.stderr.log"),
        }
    }

    /// A script this short ends before tee has started, so the log files are only complete if Bash
    /// waits for tee.
    #[rstest]
    #[case::success("true", Some(0))]
    #[case::explicit_exit("exit 3", Some(3))]
    #[case::errexit("set -e\nfalse\necho unreachable", Some(1))]
    fn captured_output_is_complete_and_keeps_exit_code(
        #[case] script: &str,
        #[case] expected_code: Option<i32>,
    ) {
        let run = run_captured(&[], |capture| {
            format!("{capture}\necho output\necho error >&2\n{script}")
        });

        assert_eq!(expected_code, run.status.code());
        assert_eq!("output\n", run.stdout_log);
        assert_eq!("error\n", run.stderr_log);
    }

    #[test]
    fn captured_output_does_not_wait_forever_for_background_processes() {
        let run = run_captured(&[], |capture| format!("{capture}\nsleep 20 &\necho output"));

        assert!(run.status.success());
        assert!(run.duration < std::time::Duration::from_secs(15));
        assert_eq!("output\n", run.stdout_log);
    }

    #[test]
    fn captured_output_inside_a_function_does_not_wait_for_the_timeout() {
        let run = run_captured(&["-u"], |capture| {
            format!("start_capture() {{\n{capture}\n}}\nstart_capture\necho output")
        });

        assert!(run.status.success());
        assert!(run.duration < std::time::Duration::from_secs(4));
        assert_eq!("output\n", run.stdout_log);
    }

    #[test]
    fn traced_stderr_log_starts_with_a_line_unique_to_the_container() {
        let run = run_captured(&["-x"], |capture| format!("{capture}\necho output"));

        let first_line = run.stderr_log.lines().next().unwrap_or_default();
        assert!(
            first_line.contains("/test/container.stderr.log"),
            "first line of the stderr log: {first_line:?}"
        );
    }

    struct RunWithBothHooks {
        status: std::process::ExitStatus,
        duration: std::time::Duration,
        log_dir: tempfile::TempDir,
    }

    impl RunWithBothHooks {
        fn stdout_log_path(&self) -> std::path::PathBuf {
            self.log_dir
                .path()
                .join("test")
                .join("container.stdout.log")
        }

        fn stdout_log(&self) -> String {
            std::fs::read_to_string(self.stdout_log_path()).unwrap_or_default()
        }

        fn shutdown_file_path(&self) -> std::path::PathBuf {
            self.log_dir.path().join(VECTOR_LOG_DIR).join(SHUTDOWN_FILE)
        }
    }

    /// Runs the script that `build_script` builds from the output capturing command, the Vector
    /// shutdown file command and the log directory, like a product container does.
    fn run_with_both_hooks(
        build_script: impl FnOnce(&str, &str, &str) -> String,
    ) -> RunWithBothHooks {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8")
            .to_owned();
        let capture = capture_shell_output(
            &log_dir_path,
            "test",
            &shell_log_config(LogLevel::INFO, LogLevel::INFO),
        );
        let manage = manage_vector_shutdown_file_command(&log_dir_path);

        let start = std::time::Instant::now();
        let status = std::process::Command::new("bash")
            .args([
                "-euo",
                "pipefail",
                "-c",
                &build_script(&capture, &manage, &log_dir_path),
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("bash can be started");

        RunWithBothHooks {
            status,
            duration: start.elapsed(),
            log_dir,
        }
    }

    /// Both commands share one EXIT trap. Whichever comes second must not replace the first one's
    /// hook: the log stays complete and the Vector shutdown file is still created.
    #[rstest]
    #[case::capture_first(true)]
    #[case::vector_first(false)]
    fn both_exit_hooks_run_in_any_order(#[case] capture_first: bool) {
        let run = run_with_both_hooks(|capture, manage, _| {
            let (first, second) = if capture_first {
                (capture, manage)
            } else {
                (manage, capture)
            };
            format!("{first}\n{second}\necho output\nexit 3")
        });

        assert_eq!(Some(3), run.status.code());
        assert_eq!("output\n", run.stdout_log());
        assert!(run.shutdown_file_path().exists());
    }

    /// The shutdown file makes Vector stop, so it must only appear once the log files are
    /// complete. A background process delays the last log line by a second, and the shutdown file
    /// must still be written after it.
    #[test]
    fn vector_shutdown_file_is_created_after_the_output_is_captured() {
        // The background process keeps the pipes to tee open for a second after the script ends.
        let run = run_with_both_hooks(|capture, manage, _| {
            format!("{manage}\n{capture}\n(sleep 1; echo late) &\necho output")
        });

        assert!(run.status.success());
        assert_eq!("output\nlate\n", run.stdout_log());
        let modified = |path: std::path::PathBuf| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .expect("the file exists")
        };
        assert!(modified(run.shutdown_file_path()) >= modified(run.stdout_log_path()));
    }

    /// A subshell inherits the parent's hooks. When the subshell that ran the output capturing
    /// ends, it must not create the Vector shutdown file, because the main script still runs.
    #[test]
    fn output_capturing_in_a_subshell_does_not_shut_down_vector() {
        let run = run_with_both_hooks(|capture, manage, log_dir| {
            formatdoc! {"
                {manage}
                (
                {capture}
                echo inner
                )
                [ -e {log_dir}/{VECTOR_LOG_DIR}/{SHUTDOWN_FILE} ] && echo early > {log_dir}/early
                echo output"
            }
        });

        assert!(run.status.success());
        assert!(!run.log_dir.path().join("early").exists());
        assert!(run.shutdown_file_path().exists());
    }

    /// A caller can run the output capturing inside a Bash function. Its state has to survive
    /// the function, or the EXIT trap waits for the full five-second timeout instead of the `tee`
    /// processes.
    #[test]
    fn both_exit_hooks_run_with_output_capturing_inside_a_function() {
        let run = run_with_both_hooks(|capture, manage, _| {
            format!("{manage}\nstart_capture() {{\n{capture}\n}}\nstart_capture\necho output")
        });

        assert!(run.status.success());
        assert!(run.duration < std::time::Duration::from_secs(4));
        assert_eq!("output\n", run.stdout_log());
        assert!(run.shutdown_file_path().exists());
    }

    /// A caller can join the command to others with `&&`. When the command before it fails, all
    /// of its lines must be skipped, not only the first one, or the trap calls a function that was
    /// never defined.
    #[rstest]
    #[case::output_capturing(true)]
    #[case::vector_shutdown(false)]
    fn whole_command_is_skipped_when_chained_after_a_failure(#[case] output_capturing: bool) {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8");
        let (command, created_path) = if output_capturing {
            (
                capture_shell_output(
                    log_dir_path,
                    "test",
                    &shell_log_config(LogLevel::INFO, LogLevel::INFO),
                ),
                log_dir.path().join("test"),
            )
        } else {
            (
                manage_vector_shutdown_file_command(log_dir_path),
                log_dir.path().join(VECTOR_LOG_DIR),
            )
        };

        let output = std::process::Command::new("bash")
            .args(["-c", &format!("false && {command}\necho after")])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("bash can be started");

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(Some(0), output.status.code(), "stderr: {stderr}");
        assert_eq!("after\n", String::from_utf8_lossy(&output.stdout));
        assert!(!stderr.contains("command not found"), "stderr: {stderr}");
        assert!(!created_path.exists());
    }

    /// Sends SIGTERM to the script itself (`$$`) after 0.3 s, while `sleep 1` runs in the
    /// foreground. In these tests Bash is not PID 1, so an unhandled SIGTERM ends it, just as the
    /// EXIT trap's own handling ends it in a container. A script that survives the signal shows
    /// that the note-only TERM trap handled it.
    const SIGTERM_DURING_A_COMMAND: &str = "(sleep 0.3; kill -TERM $$) &\nsleep 1";

    /// Deleting the Pod must not kill the running command: it finishes and the script exits 0.
    /// Without the TERM trap that only notes the signal, the EXIT trap makes Bash exit with 143
    /// in the middle of the command.
    #[test]
    fn sigterm_lets_the_running_command_finish_with_output_capturing() {
        let run = run_captured(&[], |capture| {
            format!("{capture}\n{SIGTERM_DURING_A_COMMAND}\necho done")
        });

        assert_eq!(Some(0), run.status.code());
        assert_eq!("done\n", run.stdout_log);
    }

    /// The same for the Vector shutdown trap, which a script sets before its setup steps, such as
    /// a database migration.
    #[test]
    fn sigterm_lets_the_running_command_finish_with_the_vector_shutdown_trap() {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8");

        let (exit_code, stdout) = run_container_script(&format!(
            "{manage}\n{SIGTERM_DURING_A_COMMAND}\necho done",
            manage = manage_vector_shutdown_file_command(log_dir_path),
        ));

        assert_eq!(0, exit_code);
        assert!(stdout.ends_with("done\n"));
        assert!(
            log_dir
                .path()
                .join(VECTOR_LOG_DIR)
                .join(SHUTDOWN_FILE)
                .exists()
        );
    }

    /// A Pod deleted while a setup step runs: the step finishes, then `prepare_signal_handlers`
    /// stops the script with 143 so the product never starts, and the EXIT trap still creates the
    /// Vector shutdown file.
    #[test]
    fn sigterm_before_prepare_signal_handlers_keeps_the_product_from_starting() {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8");

        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            {COMMON_BASH_TRAP_FUNCTIONS}
            {manage}
            {SIGTERM_DURING_A_COMMAND}
            echo after-the-command
            prepare_signal_handlers
            echo product-started",
            manage = manage_vector_shutdown_file_command(log_dir_path),
        });

        assert_eq!(143, exit_code);
        assert!(stdout.contains("after-the-command\n"));
        assert!(!stdout.contains("product-started"));
        assert!(
            log_dir
                .path()
                .join(VECTOR_LOG_DIR)
                .join(SHUTDOWN_FILE)
                .exists()
        );
    }

    /// The note-only TERM trap is only a fallback. A script that set its own TERM trap keeps it.
    #[test]
    fn term_trap_set_before_the_commands_is_kept() {
        let log_dir = tempfile::tempdir().expect("a temporary directory can be created");
        let log_dir_path = log_dir
            .path()
            .to_str()
            .expect("the temporary directory path is valid UTF-8");

        let (exit_code, stdout) = run_container_script(&formatdoc! {"
            trap 'echo own-trap' TERM
            {manage}
            {capture}
            trap -p TERM",
            manage = manage_vector_shutdown_file_command(log_dir_path),
            capture = capture_shell_output(
                log_dir_path,
                "test",
                &shell_log_config(LogLevel::INFO, LogLevel::INFO),
            ),
        });

        assert_eq!(0, exit_code);
        assert!(stdout.contains("trap -- 'echo own-trap' SIGTERM"));
        assert!(!stdout.contains("stackable_record_sigterm"));
    }

    #[test]
    fn log4j2_config() {
        let log_config = AutomaticContainerLogConfig {
            loggers: vec![(
                "ROOT".to_string(),
                LoggerConfig {
                    level: LogLevel::INFO,
                },
            )]
            .into_iter()
            .collect::<BTreeMap<String, LoggerConfig>>(),
            console: Some(AppenderConfig {
                level: Some(LogLevel::TRACE),
            }),
            file: Some(AppenderConfig {
                level: Some(LogLevel::ERROR),
            }),
        };

        let log4j2_properties = create_log4j2_config(
            &format!("{STACKABLE_LOG_DIR}/my-product"),
            "my-product.log4j2.xml",
            10,
            "%d{ISO8601} %-5p %m%n",
            &log_config,
        );

        assert!(log4j2_properties.contains("appenders = FILE, CONSOLE"));
        assert!(log4j2_properties.contains("appender.CONSOLE.filter.threshold.level = TRACE"));
        assert!(log4j2_properties.contains("appender.FILE.type = RollingFile"));
        assert!(log4j2_properties.contains("appender.FILE.filter.threshold.level = ERROR"));
        assert!(!log4j2_properties.contains("loggers ="));
    }

    #[test]
    fn log4j2_config_with_additional_loggers() {
        let log_config = AutomaticContainerLogConfig {
            loggers: vec![
                (
                    "ROOT".to_string(),
                    LoggerConfig {
                        level: LogLevel::INFO,
                    },
                ),
                (
                    "test".to_string(),
                    LoggerConfig {
                        level: LogLevel::INFO,
                    },
                ),
                (
                    "test_2".to_string(),
                    LoggerConfig {
                        level: LogLevel::DEBUG,
                    },
                ),
            ]
            .into_iter()
            .collect::<BTreeMap<String, LoggerConfig>>(),
            console: Some(AppenderConfig {
                level: Some(LogLevel::TRACE),
            }),
            file: Some(AppenderConfig {
                level: Some(LogLevel::ERROR),
            }),
        };

        let log4j2_properties = create_log4j2_config(
            &format!("{STACKABLE_LOG_DIR}/my-product"),
            "my-product.log4j2.xml",
            10,
            "%d{ISO8601} %-5p %m%n",
            &log_config,
        );

        assert!(log4j2_properties.contains("appenders = FILE, CONSOLE"));
        assert!(log4j2_properties.contains("appender.CONSOLE.filter.threshold.level = TRACE"));
        assert!(log4j2_properties.contains("appender.FILE.type = RollingFile"));
        assert!(log4j2_properties.contains("appender.FILE.filter.threshold.level = ERROR"));
        assert!(log4j2_properties.contains("loggers = test, test_2"));
        assert!(log4j2_properties.contains("logger.test.level = INFO"));
        assert!(log4j2_properties.contains("logger.test_2.level = DEBUG"));
    }
}
