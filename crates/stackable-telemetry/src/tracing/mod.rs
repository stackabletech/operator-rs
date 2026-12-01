//! This module contains functionality to initialize tracing Subscribers for
//! console output, file output, and OpenTelemetry OTLP export for traces, logs and metrics.
//!
//! It is intended to be used by the Stackable Data Platform operators and
//! webhooks, but it should be generic enough to be used in any application.
//!
//! To get started, see [`Tracing`].

use std::{io::IsTerminal, ops::Not, path::PathBuf};

use opentelemetry::{KeyValue, trace::TracerProvider};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::{ExporterBuildError, LogExporter, MetricExporter, SpanExporter};
use opentelemetry_sdk::{
    Resource,
    logs::SdkLoggerProvider,
    metrics::{SdkMeterProvider, exporter::PushMetricExporter},
    propagation::TraceContextPropagator,
    resource::{
        EnvResourceDetector, ResourceDetector, SdkProvidedResourceDetector,
        TelemetryResourceDetector,
    },
    trace::SdkTracerProvider,
};
use snafu::{ResultExt as _, Snafu};
use tracing::{level_filters::LevelFilter, subscriber::SetGlobalDefaultError};
use tracing_appender::rolling::{InitError, RollingFileAppender, Rotation};
use tracing_subscriber::{EnvFilter, Layer, Registry, filter::Directive, layer::SubscriberExt};

use crate::tracing::settings::{
    ConsoleLogSettings, FileLogSettings, Format, OtlpLogSettings, OtlpMetricSettings,
    OtlpTraceSettings, Settings, SettingsToggle,
};

pub mod settings;

type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors which can be encountered when initialising [`Tracing`].
#[derive(Debug, Snafu)]
pub enum Error {
    /// Indicates that [`Tracing`] failed to install the OpenTelemetry trace exporter.
    #[snafu(display("unable to install opentelemetry trace exporter"))]
    InstallOtelTraceExporter {
        #[allow(missing_docs)]
        source: ExporterBuildError,
    },

    /// Indicates that [`Tracing`] failed to install the OpenTelemetry log exporter.
    #[snafu(display("unable to install opentelemetry log exporter"))]
    InstallOtelLogExporter {
        #[allow(missing_docs)]
        source: ExporterBuildError,
    },

    /// Indicates that [`Tracing`] failed to install the OpenTelemetry metric exporter.
    #[snafu(display("unable to install opentelemetry metric exporter"))]
    InstallOtelMetricExporter {
        #[allow(missing_docs)]
        source: ExporterBuildError,
    },

    /// Indicates that [`Tracing`] failed to install the rolling file appender.
    #[snafu(display("failed to initialize rolling file appender"))]
    InitRollingFileAppender {
        #[allow(missing_docs)]
        source: InitError,
    },

    /// Indicates that [`Tracing`] failed to set the global default subscriber.
    #[snafu(display("unable to set the global default subscriber"))]
    SetGlobalDefaultSubscriber {
        #[allow(missing_docs)]
        source: SetGlobalDefaultError,
    },
}

#[rustfmt::skip]
/// Easily initialize a set of pre-configured [`Subscriber`][1] layers.
///
/// # Usage
///
/// ## Tracing Guard
///
/// The configured subscribers are active as long as the tracing guard returned by [`Tracing::init`]
/// is in scope and not dropped. Dropping it results in subscribers being shut down, which can lead
/// to loss of telemetry data when done before exiting the application. This is why it is important
/// to hold onto the guard as long as required.
///
/// <div class="warning">
///
/// Name the guard variable appropriately, do not just use `let _ = ...`, as that will drop
/// immediately.
///
/// </div>
///
/// ```
/// # use stackable_telemetry::tracing::{Tracing, Error};
/// #[tokio::main]
/// async fn main() -> Result<(), Error> {
///     let _tracing_guard = Tracing::builder() // < Scope starts here
///         .service_name("test")               // |
///         .build()                            // |
///         .init()?;                           // |
///                                             // |
///     tracing::info!("log a message");        // |
///     Ok(())                                  // < Scope ends here, guard is dropped
/// }
/// ```
///
/// ## Pre-configured Tracing Instance
///
/// There are two different styles to configure a [`Tracing`] instance: Using an opinionated pre-
/// configured instance or a fully customizable builder. The first option should be suited for
/// pretty much all operators by using sane defaults and applying best practices out-of-the-box.
/// [`Tracing::pre_configured`] lists details about environment variables, filter levels and
/// defaults used.
///
/// ```
/// use stackable_telemetry::tracing::{Error, TelemetryOptions, Tracing};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Error> {
///     let options = TelemetryOptions {
///         console_log_disabled: false,
///         console_log_format: Default::default(),
///         file_log_directory: None,
///         file_log_rotation_period: None,
///         file_log_max_files: Some(6),
///         otel_trace_exporter_enabled: true,
///         otel_log_exporter_enabled: true,
///         otel_metric_exporter_enabled: true,
///     };
///
///     let _tracing_guard = Tracing::pre_configured("test", options).init()?;
///
///     tracing::info!("log a message");
///
///     Ok(())
/// }
/// ```
///
/// Also see the documentation for [`TelemetryOptions`] which details how it can be used as CLI
/// arguments via `clap`. Additionally see [this section](#environment-variables-and-cli-arguments)
/// in the docs for a full list of environment variables and CLI arguments used by the pre-configured
/// instance.
///
/// ## Builders
///
/// When choosing the builder, there are two different styles to configure individual subscribers:
/// Using the sophisticated [`SettingsBuilder`](settings::SettingsBuilder) or the simplified tuple style for basic
/// configuration. Four subscribers are supported: console output, file output, OTLP log export, and
/// OTLP trace export. OTLP metric export is configured alongside them with
/// [`TracingBuilder::with_otlp_metric_exporter`].
///
/// ### Basic Configuration
///
/// A basic configuration of subscribers can be done by using 2-tuples or 3-tuples, also called
/// doubles and triples. Using tuples, the subscriber can be enabled/disabled and it's environment
/// variable and default level can be set.
///
/// ```
/// use stackable_telemetry::tracing::{Error, Tracing, settings::Settings};
/// use tracing_subscriber::filter::LevelFilter;
///
/// #[tokio::main]
/// async fn main() -> Result<(), Error> {
///     // This can come from a `clap` argument for example. The enabled builder
///     // function below allows enabling/disabling certain subscribers during
///     // runtime.
///     let otlp_log_flag = false;
///
///     let _tracing_guard = Tracing::builder()
///         .service_name("test")
///         .with_console_output(("TEST_CONSOLE", LevelFilter::INFO))
///         .with_otlp_log_exporter(("TEST_OTLP_LOG", LevelFilter::DEBUG, otlp_log_flag))
///         .build()
///         .init()?;
///
///     tracing::info!("log a message");
///
///     Ok(())
/// }
/// ```
///
/// ### Advanced Configuration
///
/// More advanced configurations can be done via the [`Settings::builder`] function. Each
/// subscriber provides specific settings based on a common set of options. These options can be
/// customized via the following methods:
///
/// - [`SettingsBuilder::console_log_settings_builder`](settings::SettingsBuilder::console_log_settings_builder)
/// - [`SettingsBuilder::otlp_log_settings_builder`](settings::SettingsBuilder::otlp_log_settings_builder)
/// - [`SettingsBuilder::otlp_trace_settings_builder`](settings::SettingsBuilder::otlp_trace_settings_builder)
///
/// ```
/// # use stackable_telemetry::tracing::{Tracing, Error, settings::Settings};
/// # use tracing_subscriber::filter::LevelFilter;
/// #[tokio::main]
/// async fn main() -> Result<(), Error> {
///     // Control the otlp_log subscriber at runtime
///     let otlp_log_flag = false;
///
///     let _tracing_guard = Tracing::builder()
///         .service_name("test")
///         .with_console_output(
///             Settings::builder()
///                 .with_environment_variable("CONSOLE_LOG")
///                 .with_default_level(LevelFilter::INFO)
///                 .build(),
///         )
///         .with_file_output(
///             Settings::builder()
///                 .with_environment_variable("FILE_LOG")
///                 .with_default_level(LevelFilter::INFO)
///                 .file_log_settings_builder("/tmp/logs", "operator.log")
///                 .build(),
///         )
///         .with_otlp_log_exporter(otlp_log_flag.then(|| {
///             Settings::builder()
///                 .with_environment_variable("OTLP_LOG")
///                 .with_default_level(LevelFilter::DEBUG)
///                 .build()
///         }))
///         .with_otlp_trace_exporter(
///             Settings::builder()
///                 .with_environment_variable("OTLP_TRACE")
///                 .with_default_level(LevelFilter::TRACE)
///                 .build(),
///         )
///         .build()
///         .init()?;
///
///     tracing::info!("log a message");
///
///     Ok(())
/// }
/// ```
///
/// ## Environment Variables and CLI Arguments
///
/// <div class="warning">
///
/// It should be noted that the CLI arguments (listed in parentheses) are only available when the
/// `clap` feature is enabled.
///
/// </div>
///
/// ### Console logs
///
/// - `CONSOLE_LOG_DISABLED` (`--console-log-disabled`): Disables console logs when set to `true`.
/// - `CONSOLE_LOG_FORMAT` (`--console-log-format`): Set the format for the console logs.
/// - `CONSOLE_LOG_LEVEL`: Set the log level for the console logs.
///
/// ### File logs
///
/// - `FILE_LOG_DIRECTORY` (`--file-log-directory`): Enable the file logs and set the file log directory.
/// - `FILE_LOG_ROTATION_PERIOD` (`--file-log-rotation-period`): Set the rotation period of log files.
/// - `FILE_LOG_MAX_FILES` (`--file-log-max-files`): Set the maximum number of log files to keep.
/// - `FILE_LOG_LEVEL`: Set the log level for file logs.
///
/// ### OTEL logs
///
/// - `OTEL_LOG_EXPORTER_ENABLED` (`--otel-log-exporter-enabled`): Enable exporting OTEL logs.
/// - `OTEL_LOG_EXPORTER_LEVEL`: Set the log level for OTEL logs.
///
/// ### OTEL traces
///
/// - `OTEL_TRACE_EXPORTER_ENABLED` (`--otel-trace-exporter-enabled`): Enable exporting OTEL traces.
/// - `OTEL_TRACE_EXPORTER_LEVEL`: Set the log level for OTEL traces.
///
/// ### OTEL metrics
///
/// - `OTEL_METRIC_EXPORTER_ENABLED` (`--otel-metric-exporter-enabled`): Enable exporting OTEL
///   metrics. Instruments are created through [`opentelemetry::global::meter`], which this sets up.
///
/// # Additional Configuration
///
/// You can configure the OTLP trace, log and metric exports through the variables defined in the opentelemetry crates:
///
/// - `OTEL_EXPORTER_OTLP_COMPRESSION` (defaults to none, but can be set to `gzip`).
/// - `OTEL_EXPORTER_OTLP_ENDPOINT` (defaults to `http://localhost:4317`, with the `grpc-tonic` feature (default)).
/// - `OTEL_EXPORTER_OTLP_TIMEOUT`
/// - `OTEL_EXPORTER_OTLP_HEADERS`
/// - `OTEL_RESOURCE_ATTRIBUTES`: additional resource attributes. `service.instance.id` defaults to
///   a random UUID per process, so replicas of the same service export separate metric series.
///   Setting it here overrides that default.
///
/// _See the defaults in the [opentelemetry-otlp][2] crate._
///
/// ## Tracing exporter overrides
///
/// OTLP Exporter settings:
///
/// - `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
/// - `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT`
/// - `OTEL_EXPORTER_OTLP_TRACES_COMPRESSION`
/// - `OTEL_EXPORTER_OTLP_TRACES_HEADERS`
///
/// General Span and Trace settings:
///
/// - `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`
/// - `OTEL_SPAN_EVENT_COUNT_LIMIT`
/// - `OTEL_SPAN_LINK_COUNT_LIMIT`
/// - `OTEL_TRACES_SAMPLER` (Defaults to `parentbased_always_on`. If "traceidratio" or "parentbased_traceidratio", then `OTEL_TRACES_SAMPLER_ARG`)
///
/// Batch Span Processor settings:
///
/// - `OTEL_BSP_MAX_QUEUE_SIZE`
/// - `OTEL_BSP_SCHEDULE_DELAY`
/// - `OTEL_BSP_MAX_EXPORT_BATCH_SIZE`
/// - `OTEL_BSP_EXPORT_TIMEOUT`
/// - `OTEL_BSP_MAX_CONCURRENT_EXPORTS`
///
/// _See defaults in the opentelemetry_sdk crate under [trace::config][3] and [trace::span_processor][4]._
///
/// ## Log exporter overrides
///
/// OTLP exporter settings:
///
/// - `OTEL_EXPORTER_OTLP_LOGS_COMPRESSION`
/// - `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`
/// - `OTEL_EXPORTER_OTLP_LOGS_TIMEOUT`
/// - `OTEL_EXPORTER_OTLP_LOGS_HEADERS`
///
/// Batch Log Record Processor settings:
///
/// - `OTEL_BLRP_MAX_QUEUE_SIZE`
/// - `OTEL_BLRP_SCHEDULE_DELAY`
/// - `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE`
/// - `OTEL_BLRP_EXPORT_TIMEOUT`
///
/// _See defaults in the opentelemetry_sdk crate under [log::log_processor][5]._
///
/// ## Metric exporter overrides
///
/// OTLP exporter settings:
///
/// - `OTEL_EXPORTER_OTLP_METRICS_COMPRESSION`
/// - `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`
/// - `OTEL_EXPORTER_OTLP_METRICS_TIMEOUT`: also bounds each periodic export, because the periodic
///   reader enforces no timeout of its own.
/// - `OTEL_EXPORTER_OTLP_METRICS_HEADERS`
/// - `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` (`cumulative`, `delta` or `lowmemory`,
///   defaults to `cumulative`).
///
/// Periodic reader settings:
///
/// - `OTEL_METRIC_EXPORT_INTERVAL` (milliseconds, defaults to 60000).
///
/// [1]: tracing::Subscriber
/// [2]: https://docs.rs/opentelemetry-otlp/latest/src/opentelemetry_otlp/exporter/mod.rs.html
/// [3]: https://docs.rs/opentelemetry_sdk/latest/src/opentelemetry_sdk/trace/config.rs.html
/// [4]: https://docs.rs/opentelemetry_sdk/latest/src/opentelemetry_sdk/trace/span_processor.rs.html
/// [5]: https://docs.rs/opentelemetry_sdk/latest/src/opentelemetry_sdk/logs/log_processor.rs.html
pub struct Tracing {
    service_name: &'static str,
    console_log_settings: ConsoleLogSettings,
    file_log_settings: FileLogSettings,
    otlp_log_settings: OtlpLogSettings,
    otlp_trace_settings: OtlpTraceSettings,
    otlp_metric_settings: OtlpMetricSettings,

    logger_provider: Option<SdkLoggerProvider>,
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
}

impl Tracing {
    /// The environment variable used to set the console log level filter.
    pub const CONSOLE_LOG_LEVEL_ENV: &str = "CONSOLE_LOG_LEVEL";
    /// The environment variable used to set the rolling file log level filter.
    pub const FILE_LOG_LEVEL_ENV: &str = "FILE_LOG_LEVEL";
    /// The filename used for the rolling file logs.
    pub const FILE_LOG_SUFFIX: &str = "tracing-rs.json";
    /// The environment variable used to set the OTEL log level filter.
    pub const OTEL_LOG_EXPORTER_LEVEL_ENV: &str = "OTEL_LOG_EXPORTER_LEVEL";
    /// The environment variable used to set the OTEL trace level filter.
    pub const OTEL_TRACE_EXPORTER_LEVEL_ENV: &str = "OTEL_TRACE_EXPORTER_LEVEL";

    /// Creates and returns a [`TracingBuilder`].
    pub fn builder() -> TracingBuilder<builder_state::PreServiceName> {
        TracingBuilder::default()
    }

    /// Creates an returns a pre-configured [`Tracing`] instance which can be initialized by
    /// calling [`Tracing::init()`].
    ///
    /// Also see [this section](#environment-variables-and-cli-arguments) in the docs for all full
    /// list of environment variables and CLI arguments used by the pre-configured instance.
    ///
    /// ### Default Levels
    ///
    /// - Console logs: INFO
    /// - File logs: INFO
    /// - OTEL logs: INFO
    /// - OTEL traces: INFO
    ///
    /// ### Default Values
    ///
    /// - If `rolling_logs_period` is [`None`], this function will use a default value of
    ///   [`RotationPeriod::Never`].
    pub fn pre_configured(service_name: &'static str, options: TelemetryOptions) -> Self {
        let TelemetryOptions {
            console_log_disabled,
            console_log_format,
            file_log_directory,
            file_log_rotation_period,
            file_log_max_files,
            otel_trace_exporter_enabled,
            otel_log_exporter_enabled,
            otel_metric_exporter_enabled,
        } = options;

        let file_log_rotation_period = file_log_rotation_period.unwrap_or_default();

        Self::builder()
            .service_name(service_name)
            .with_console_output(console_log_disabled.not().then(|| {
                Settings::builder()
                    .with_environment_variable(Self::CONSOLE_LOG_LEVEL_ENV)
                    .with_default_level(LevelFilter::INFO)
                    .console_log_settings_builder()
                    .with_log_format(console_log_format)
                    .build()
            }))
            .with_file_output(file_log_directory.map(|log_directory| {
                Settings::builder()
                    .with_environment_variable(Self::FILE_LOG_LEVEL_ENV)
                    .with_default_level(LevelFilter::INFO)
                    .file_log_settings_builder(log_directory, Self::FILE_LOG_SUFFIX)
                    .with_rotation_period(file_log_rotation_period)
                    .with_max_files(file_log_max_files)
                    .build()
            }))
            .with_otlp_log_exporter((
                Self::OTEL_LOG_EXPORTER_LEVEL_ENV,
                LevelFilter::INFO,
                otel_log_exporter_enabled,
            ))
            .with_otlp_trace_exporter((
                Self::OTEL_TRACE_EXPORTER_LEVEL_ENV,
                LevelFilter::INFO,
                otel_trace_exporter_enabled,
            ))
            .with_otlp_metric_exporter(
                otel_metric_exporter_enabled.then_some(OtlpMetricSettings::Enabled),
            )
            .build()
    }

    /// Initialize the configured tracing subscribers, returning a guard that
    /// will shutdown the subscribers when dropped.
    ///
    /// The OTLP exporters use gRPC through tonic, so with any of them enabled this must be called
    /// within a Tokio runtime. Dropping the guard shuts the enabled OTLP providers down. On the main
    /// thread of a current-thread runtime, each of them blocks for up to five seconds and loses its
    /// final export, so drop the guard on a multi-threaded runtime (as `#[tokio::main]` sets up by
    /// default) or in `spawn_blocking`.
    ///
    /// Instruments created through [`opentelemetry::global::meter`] before `init` installed the
    /// meter provider stay no-ops, so create them afterwards.
    ///
    /// <div class="warning">
    /// Name the guard variable appropriately, do not just use <code>let _ =</code>, as that will drop
    /// immediately.
    /// </div>
    //
    // SAFETY: We purposefully allow the `clippy::unwrap_in_result` lint below in this function.
    // We can use expect here, because the directives are defined as a constant value which must be
    // able to be parsed.
    //
    // FIXME (@Techassi): This attribute can be used on individual unwrap and expect calls since
    // Rust 1.91.0. We should move this attribute to not contaminate an unnecessarily large scope
    // once we bump the toolchain to 1.91.0.
    // See https://github.com/rust-lang/rust-clippy/pull/15445
    #[allow(clippy::unwrap_in_result)]
    #[allow(clippy::too_many_lines)]
    pub fn init(mut self) -> Result<Self> {
        let mut layers: Vec<Box<dyn Layer<Registry> + Sync + Send>> = Vec::new();
        let resource = otlp_resource(
            self.service_name,
            &[
                Box::new(SdkProvidedResourceDetector),
                Box::new(TelemetryResourceDetector),
                Box::new(EnvResourceDetector::new()),
            ],
        );

        if let ConsoleLogSettings::Enabled {
            common_settings,
            log_format,
        } = &self.console_log_settings
        {
            let env_filter_layer = env_filter_builder(
                common_settings.environment_variable,
                common_settings.default_level,
            );

            // NOTE (@NickLarsenNZ): There is no elegant way to build the layer depending on formats because the types
            // returned from each subscriber "modifier" function is different (sometimes with different generics).
            // tracing-subscriber does not auto-detect whether stdout is a terminal
            // (https://github.com/tokio-rs/tracing/issues/1160), so we check explicitly.
            let use_ansi = std::io::stdout().is_terminal();

            match log_format {
                Format::Plain => {
                    let console_output_layer = tracing_subscriber::fmt::layer()
                        .with_ansi(use_ansi)
                        .with_filter(env_filter_layer);
                    layers.push(console_output_layer.boxed());
                }
                Format::Json => {
                    let console_output_layer = tracing_subscriber::fmt::layer()
                        .json()
                        .with_ansi(use_ansi)
                        .with_filter(env_filter_layer);
                    layers.push(console_output_layer.boxed());
                }
            }
        }

        if let FileLogSettings::Enabled {
            common_settings,
            file_log_dir,
            rotation_period,
            filename_suffix,
            max_log_files,
        } = &self.file_log_settings
        {
            let env_filter_layer = env_filter_builder(
                common_settings.environment_variable,
                common_settings.default_level,
            );

            let file_appender = RollingFileAppender::builder()
                .rotation(rotation_period.clone())
                .filename_prefix(self.service_name.to_string())
                .filename_suffix(filename_suffix);

            let file_appender = if let Some(max_log_files) = max_log_files {
                file_appender.max_log_files(*max_log_files)
            } else {
                file_appender
            };

            let file_appender = file_appender
                .build(file_log_dir)
                .context(InitRollingFileAppenderSnafu)?;

            layers.push(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(file_appender)
                    .with_filter(env_filter_layer)
                    .boxed(),
            );
        }

        if let OtlpLogSettings::Enabled { common_settings } = &self.otlp_log_settings {
            let env_filter_layer = env_filter_builder(
                common_settings.environment_variable,
                common_settings.default_level,
            )
            // TODO (@NickLarsenNZ): Remove this directive once https://github.com/open-telemetry/opentelemetry-rust/issues/761 is resolved
            .add_directive("h2=off".parse().expect("invalid directive"));

            let log_exporter = LogExporter::builder()
                .with_tonic()
                .build()
                .context(InstallOtelLogExporterSnafu)?;

            let logger_provider = SdkLoggerProvider::builder()
                .with_batch_exporter(log_exporter)
                .with_resource(resource.clone())
                .build();

            // Convert `tracing::Event` to OpenTelemetry logs
            layers.push(
                OpenTelemetryTracingBridge::new(&logger_provider)
                    .with_filter(env_filter_layer)
                    .boxed(),
            );
            self.logger_provider = Some(logger_provider);
        }

        if let OtlpTraceSettings::Enabled { common_settings } = &self.otlp_trace_settings {
            let env_filter_layer = env_filter_builder(
                // todo, deref?
                common_settings.environment_variable,
                common_settings.default_level,
            )
            // TODO (@NickLarsenNZ): Remove this directive once https://github.com/open-telemetry/opentelemetry-rust/issues/761 is resolved
            .add_directive("h2=off".parse().expect("invalid directive"));

            let trace_exporter = SpanExporter::builder()
                .with_tonic()
                .build()
                .context(InstallOtelTraceExporterSnafu)?;

            let tracer_provider = SdkTracerProvider::builder()
                .with_batch_exporter(trace_exporter)
                .with_resource(resource.clone())
                .build();

            let tracer = tracer_provider.tracer(self.service_name);

            layers.push(
                tracing_opentelemetry::layer()
                    .with_tracer(tracer)
                    .with_filter(env_filter_layer)
                    .boxed(),
            );
            self.tracer_provider = Some(tracer_provider);

            opentelemetry::global::set_text_map_propagator(
                // NOTE (@NickLarsenNZ): There are various propagators. Eg: TraceContextPropagator
                // standardises HTTP headers to propagate trace-id, parent-id, etc... while the
                // BaggagePropagator sets a "baggage" header with the value being key=value pairs. There
                // are other kinds too. There is also B3 and Jaeger, and some legacy stuff like OT Trace // typos:ignore-line
                // and OpenCensus.
                // See: https://opentelemetry.io/docs/specs/otel/context/api-propagators/
                TraceContextPropagator::new(),
            );
        }

        if self.otlp_metric_settings.is_enabled() {
            let metric_exporter = MetricExporter::builder()
                .with_tonic()
                .build()
                .context(InstallOtelMetricExporterSnafu)?;
            let meter_provider = meter_provider(metric_exporter, resource);

            opentelemetry::global::set_meter_provider(meter_provider.clone());
            self.meter_provider = Some(meter_provider);
        }

        if !layers.is_empty() {
            // Add the layers to the tracing_subscriber Registry (console,
            // tracing (OTLP), logging (OTLP))
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layers))
                .context(SetGlobalDefaultSubscriberSnafu)?;
        }

        // IMPORTANT: we must return self, otherwise Drop will be called and uninitialise tracing
        Ok(self)
    }
}

impl Drop for Tracing {
    fn drop(&mut self) {
        tracing::debug!(
            opentelemetry.tracing.enabled = self.otlp_trace_settings.is_enabled(),
            opentelemetry.logger.enabled = self.otlp_log_settings.is_enabled(),
            opentelemetry.meter.enabled = self.otlp_metric_settings.is_enabled(),
            "shutting down opentelemetry OTLP providers"
        );

        // The logger provider shuts down last, so that errors from the other providers are
        // still exported as OTLP logs.
        if let Some(meter_provider) = &self.meter_provider
            && let Err(error) = meter_provider.shutdown()
        {
            tracing::error!(%error, "unable to shutdown MeterProvider");
        }

        if let Some(tracer_provider) = &self.tracer_provider
            && let Err(error) = tracer_provider.shutdown()
        {
            tracing::error!(%error, "unable to shutdown TracerProvider");
        }

        if let Some(logger_provider) = &self.logger_provider
            && let Err(error) = logger_provider.shutdown()
        {
            tracing::error!(%error, "unable to shutdown LoggerProvider");
        }
    }
}

/// Builds the resource shared by all OTLP providers.
///
/// `service.instance.id` is a random UUID unless one of the `detectors` sets it, so a value from
/// `OTEL_RESOURCE_ATTRIBUTES` wins. `service_name` wins over every detector.
fn otlp_resource(service_name: &'static str, detectors: &[Box<dyn ResourceDetector>]) -> Resource {
    Resource::builder_empty()
        .with_attribute(KeyValue::new(
            opentelemetry_semantic_conventions::resource::SERVICE_INSTANCE_ID,
            uuid::Uuid::new_v4().to_string(),
        ))
        .with_detectors(detectors)
        .with_service_name(service_name)
        .build()
}

/// Builds a meter provider that exports through `exporter` every `OTEL_METRIC_EXPORT_INTERVAL`.
fn meter_provider(exporter: impl PushMetricExporter, resource: Resource) -> SdkMeterProvider {
    SdkMeterProvider::builder()
        .with_periodic_exporter(exporter)
        .with_resource(resource)
        .build()
}

/// This trait is only used for the typestate builder and cannot be implemented
/// outside of this crate.
///
/// The only reason it has pub visibility is because it needs to be at least as
/// visible as the types that use it.
#[doc(hidden)]
pub trait BuilderState: private::Sealed {}

/// This private module holds the [`Sealed`][1] trait that is used by the
/// [`BuilderState`], so that it cannot be implemented outside of this crate.
///
/// We impl Sealed for any types that will use the trait that we want to
/// restrict impls on. In this case, the [`BuilderState`] trait.
///
/// [1]: private::Sealed
#[doc(hidden)]
mod private {
    use crate::tracing::builder_state::{Config, PreServiceName};

    pub trait Sealed {}

    impl Sealed for PreServiceName {}
    impl Sealed for Config {}
}

/// This module holds the possible states that the builder is in.
///
/// Each state will implement [`BuilderState`] (with no methods), and the
/// Builder struct ([`TracingBuilder`]) itself will be implemented with
/// each state as a generic parameter.
/// This allows only the methods to be called when the builder is in the
/// applicable state.
#[doc(hidden)]
mod builder_state {
    /// The initial state, before the service name is set.
    #[derive(Default)]
    pub struct PreServiceName;

    /// The state that allows you to configure the supported [`Subscriber`][1]
    /// [`Layer`][2].
    ///
    /// [1]: tracing::Subscriber
    /// [2]: tracing_subscriber::layer::Layer
    #[derive(Default)]
    pub struct Config;
}

// Make the states usable
#[doc(hidden)]
impl BuilderState for builder_state::PreServiceName {}

#[doc(hidden)]
impl BuilderState for builder_state::Config {}

/// Makes it easy to build a valid [`Tracing`] instance.
#[derive(Default)]
pub struct TracingBuilder<S: BuilderState> {
    service_name: Option<&'static str>,
    console_log_settings: ConsoleLogSettings,
    file_log_settings: FileLogSettings,
    otlp_log_settings: OtlpLogSettings,
    otlp_trace_settings: OtlpTraceSettings,
    otlp_metric_settings: OtlpMetricSettings,

    /// Allow the generic to be used (needed for impls).
    _marker: std::marker::PhantomData<S>,
}

impl TracingBuilder<builder_state::PreServiceName> {
    /// Set the service name used in OTLP exports, and console output.
    ///
    /// A service name is required for valid OTLP telemetry.
    pub fn service_name(self, service_name: &'static str) -> TracingBuilder<builder_state::Config> {
        TracingBuilder {
            service_name: Some(service_name),
            ..Default::default()
        }
    }
}

impl TracingBuilder<builder_state::Config> {
    /// Enable the console output tracing subscriber and set the default
    /// [`LevelFilter`] which is overridable through the given environment
    /// variable.
    pub fn with_console_output(self, console_log_settings: impl Into<ConsoleLogSettings>) -> Self {
        Self {
            console_log_settings: console_log_settings.into(),
            ..self
        }
    }

    /// Enable the file output tracing subscriber and set the default
    /// [`LevelFilter`] which is overridable through the given environment
    /// variable.
    pub fn with_file_output(self, file_log_settings: impl Into<FileLogSettings>) -> Self {
        Self {
            file_log_settings: file_log_settings.into(),
            ..self
        }
    }

    /// Enable the OTLP logging subscriber and set the default [`LevelFilter`]
    /// which is overridable through the given environment variable.
    ///
    /// You can configure the OTLP log exports through the variables defined
    /// in the opentelemetry crates. See [`Tracing`].
    pub fn with_otlp_log_exporter(self, otlp_log_settings: impl Into<OtlpLogSettings>) -> Self {
        Self {
            otlp_log_settings: otlp_log_settings.into(),
            ..self
        }
    }

    /// Enable the OTLP tracing subscriber and set the default [`LevelFilter`]
    /// which is overridable through the given environment variable.
    ///
    /// You can configure the OTLP trace exports through the variables defined
    /// in the opentelemetry crates. See [`Tracing`].
    pub fn with_otlp_trace_exporter(
        self,
        otlp_trace_settings: impl Into<OtlpTraceSettings>,
    ) -> Self {
        Self {
            otlp_trace_settings: otlp_trace_settings.into(),
            ..self
        }
    }

    /// Enable the OTLP metric exporter and install its meter provider as the global one, so that
    /// instruments created through [`opentelemetry::global::meter`] are exported. Instruments
    /// created before [`Tracing::init`] stay no-ops.
    ///
    /// You can configure the OTLP metric exports through the variables defined
    /// in the opentelemetry crates. See [`Tracing`].
    pub fn with_otlp_metric_exporter(
        self,
        otlp_metric_settings: impl Into<OtlpMetricSettings>,
    ) -> Self {
        Self {
            otlp_metric_settings: otlp_metric_settings.into(),
            ..self
        }
    }

    /// Consumes self and returns a valid [`Tracing`] instance.
    ///
    /// Once built, you can call [`Tracing::init`] to enable the configured
    /// tracing subscribers.
    pub fn build(self) -> Tracing {
        Tracing {
            service_name: self
                .service_name
                .expect("service_name must be configured at this point"),
            console_log_settings: self.console_log_settings,
            otlp_log_settings: self.otlp_log_settings,
            otlp_trace_settings: self.otlp_trace_settings,
            otlp_metric_settings: self.otlp_metric_settings,
            file_log_settings: self.file_log_settings,
            logger_provider: None,
            tracer_provider: None,
            meter_provider: None,
        }
    }
}

/// Create an [`EnvFilter`] configured with the given environment variable and default [`Directive`].
fn env_filter_builder(env_var: &str, default_directive: impl Into<Directive>) -> EnvFilter {
    EnvFilter::builder()
        .with_env_var(env_var)
        .with_default_directive(default_directive.into())
        .from_env_lossy()
}

/// Contains options which can be passed to [`Tracing::pre_configured()`].
///
/// Additionally, this struct can be used as operator CLI arguments. This functionality is only
/// available if the feature `clap` is enabled.
#[cfg_attr(
    feature = "clap",
    doc = r"
```
# use stackable_telemetry::tracing::TelemetryOptions;
use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[arg(short, long)]
    namespace: String,

    #[clap(flatten)]
    telemetry_arguments: TelemetryOptions,
}
```
"
)]
#[cfg_attr(
    feature = "clap",
    derive(clap::Args, PartialEq, Eq),
    command(next_help_heading = "Telemetry Options")
)]
#[derive(Debug, Default)]
// Each bool is an independent on/off CLI flag, not a state that an enum would model better.
#[expect(clippy::struct_excessive_bools)]
pub struct TelemetryOptions {
    /// Disable console logs.
    #[cfg_attr(feature = "clap", arg(long, env, group = "console_log"))]
    pub console_log_disabled: bool,

    /// Console log format.
    #[cfg_attr(
        feature = "clap",
        arg(long, env, group = "console_log", default_value_t)
    )]
    pub console_log_format: Format,

    /// Enable logging to files located in the specified DIRECTORY.
    #[cfg_attr(
        feature = "clap",
        arg(long, env, value_name = "DIRECTORY", group = "file_log")
    )]
    pub file_log_directory: Option<PathBuf>,

    /// Time PERIOD after which log files are rolled over.
    #[cfg_attr(
        feature = "clap",
        arg(long, env, value_name = "PERIOD", requires = "file_log")
    )]
    pub file_log_rotation_period: Option<RotationPeriod>,

    /// Maximum NUMBER of log files to keep.
    #[cfg_attr(
        feature = "clap",
        arg(long, env, value_name = "NUMBER", requires = "file_log")
    )]
    pub file_log_max_files: Option<usize>,

    /// Enable exporting OpenTelemetry traces via OTLP.
    #[cfg_attr(feature = "clap", arg(long, env))]
    pub otel_trace_exporter_enabled: bool,

    /// Enable exporting OpenTelemetry logs via OTLP.
    #[cfg_attr(feature = "clap", arg(long, env))]
    pub otel_log_exporter_enabled: bool,

    /// Enable exporting OpenTelemetry metrics via OTLP.
    #[cfg_attr(feature = "clap", arg(long, env))]
    pub otel_metric_exporter_enabled: bool,
}

/// Supported periods when the log file is rolled over.
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[derive(Clone, Debug, Default, PartialEq, Eq, strum::Display, strum::EnumString)]
#[strum(serialize_all = "snake_case")]
#[allow(missing_docs)]
pub enum RotationPeriod {
    Minutely,
    Hourly,
    Daily,

    #[default]
    Never,
}

impl From<RotationPeriod> for Rotation {
    fn from(value: RotationPeriod) -> Self {
        match value {
            RotationPeriod::Minutely => Self::MINUTELY,
            RotationPeriod::Hourly => Self::HOURLY,
            RotationPeriod::Daily => Self::DAILY,
            RotationPeriod::Never => Self::NEVER,
        }
    }
}

#[cfg(test)]
mod test {
    use std::path::PathBuf;

    use opentelemetry::{Key, metrics::MeterProvider as _};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, data::ScopeMetrics};
    use opentelemetry_semantic_conventions::resource::{SERVICE_INSTANCE_ID, SERVICE_NAME};
    use rstest::rstest;
    use settings::Settings;
    use tracing::level_filters::LevelFilter;
    use tracing_appender::rolling::Rotation;

    use super::*;

    #[test]
    fn builder_basic_construction() {
        let trace_guard = Tracing::builder().service_name("test").build();

        assert_eq!(trace_guard.service_name, "test");
    }

    #[test]
    fn builder_with_console_output() {
        let trace_guard = Tracing::builder()
            .service_name("test")
            .with_console_output(
                Settings::builder()
                    .with_environment_variable("ABC_A")
                    .with_default_level(LevelFilter::TRACE)
                    .build(),
            )
            .with_console_output(
                Settings::builder()
                    .with_environment_variable("ABC_B")
                    .with_default_level(LevelFilter::DEBUG)
                    .build(),
            )
            .build();

        assert_eq!(
            trace_guard.console_log_settings,
            ConsoleLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_B",
                    default_level: LevelFilter::DEBUG
                },
                log_format: Format::default()
            }
        );

        assert!(trace_guard.file_log_settings.is_disabled());
        assert!(trace_guard.otlp_log_settings.is_disabled());
        assert!(trace_guard.otlp_trace_settings.is_disabled());
    }

    #[test]
    fn builder_with_console_output_double() {
        let trace_guard = Tracing::builder()
            .service_name("test")
            .with_console_output(("ABC_A", LevelFilter::TRACE))
            .build();

        assert_eq!(
            trace_guard.console_log_settings,
            ConsoleLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_A",
                    default_level: LevelFilter::TRACE,
                },
                log_format: Format::default()
            }
        );
    }

    #[rstest]
    #[case(false)]
    #[case(true)]
    fn builder_with_console_output_triple(#[case] enabled: bool) {
        let trace_guard = Tracing::builder()
            .service_name("test")
            .with_console_output(("ABC_A", LevelFilter::TRACE, enabled))
            .build();

        let expected = if enabled {
            ConsoleLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_A",
                    default_level: LevelFilter::TRACE,
                },
                log_format: Format::default(),
            }
        } else {
            ConsoleLogSettings::Disabled
        };

        assert_eq!(trace_guard.console_log_settings, expected);
    }

    #[test]
    fn builder_with_all() {
        let trace_guard = Tracing::builder()
            .service_name("test")
            .with_console_output(
                Settings::builder()
                    .with_environment_variable("ABC_CONSOLE")
                    .with_default_level(LevelFilter::INFO)
                    .build(),
            )
            .with_file_output(
                Settings::builder()
                    .with_environment_variable("ABC_FILE")
                    .with_default_level(LevelFilter::INFO)
                    .file_log_settings_builder(PathBuf::from("/abc_file_dir"), "tracing-rs.json")
                    .build(),
            )
            .with_otlp_log_exporter(
                Settings::builder()
                    .with_environment_variable("ABC_OTLP_LOG")
                    .with_default_level(LevelFilter::DEBUG)
                    .build(),
            )
            .with_otlp_trace_exporter(
                Settings::builder()
                    .with_environment_variable("ABC_OTLP_TRACE")
                    .with_default_level(LevelFilter::TRACE)
                    .build(),
            )
            .build();

        assert_eq!(
            trace_guard.console_log_settings,
            ConsoleLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_CONSOLE",
                    default_level: LevelFilter::INFO
                },
                log_format: Format::default()
            }
        );
        assert_eq!(
            trace_guard.file_log_settings,
            FileLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_FILE",
                    default_level: LevelFilter::INFO
                },
                file_log_dir: PathBuf::from("/abc_file_dir"),
                rotation_period: Rotation::NEVER,
                filename_suffix: "tracing-rs.json".to_owned(),
                max_log_files: None,
            }
        );
        assert_eq!(
            trace_guard.otlp_log_settings,
            OtlpLogSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_OTLP_LOG",
                    default_level: LevelFilter::DEBUG
                },
            }
        );
        assert_eq!(
            trace_guard.otlp_trace_settings,
            OtlpTraceSettings::Enabled {
                common_settings: Settings {
                    environment_variable: "ABC_OTLP_TRACE",
                    default_level: LevelFilter::TRACE
                }
            }
        );
    }

    #[test]
    fn builder_with_options() {
        let enable_console_output = true;
        let enable_filelog_output = true;
        let enable_otlp_trace = true;
        let enable_otlp_log = false;

        let tracing_guard = Tracing::builder()
            .service_name("test")
            .with_console_output(enable_console_output.then(|| {
                Settings::builder()
                    .with_environment_variable("ABC_CONSOLE")
                    .build()
            }))
            .with_file_output(enable_filelog_output.then(|| {
                Settings::builder()
                    .with_environment_variable("ABC_FILELOG")
                    .file_log_settings_builder("/dev/null", "tracing-rs.json")
                    .build()
            }))
            .with_otlp_trace_exporter(enable_otlp_trace.then(|| {
                Settings::builder()
                    .with_environment_variable("ABC_OTLP_TRACE")
                    .build()
            }))
            .with_otlp_log_exporter(enable_otlp_log.then(|| {
                Settings::builder()
                    .with_environment_variable("ABC_OTLP_LOG")
                    .build()
            }))
            .build();

        assert!(tracing_guard.console_log_settings.is_enabled());
        assert!(tracing_guard.file_log_settings.is_enabled());
        assert!(tracing_guard.otlp_trace_settings.is_enabled());
        assert!(tracing_guard.otlp_log_settings.is_disabled());
        assert!(tracing_guard.otlp_metric_settings.is_disabled());
    }

    #[test]
    fn builder_with_otlp_metric_exporter() {
        let tracing = Tracing::builder()
            .service_name("test")
            .with_otlp_metric_exporter(OtlpMetricSettings::Enabled)
            .build();

        assert!(tracing.otlp_metric_settings.is_enabled());
    }

    struct FixedDetector(Resource);

    impl ResourceDetector for FixedDetector {
        fn detect(&self) -> Resource {
            self.0.clone()
        }
    }

    fn instance_id(resource: &Resource) -> Option<String> {
        resource
            .get(&Key::from_static_str(SERVICE_INSTANCE_ID))
            .map(|value| value.to_string())
    }

    #[test]
    fn otlp_resource_sets_random_service_instance_id() {
        let first = otlp_resource("test", &[]);
        let second = otlp_resource("test", &[]);

        let first_id = instance_id(&first).expect("service.instance.id is set");
        uuid::Uuid::parse_str(&first_id).expect("service.instance.id is a UUID");
        assert_ne!(Some(first_id), instance_id(&second));
    }

    #[test]
    fn otlp_resource_prefers_detected_service_instance_id() {
        let detected = Resource::builder_empty()
            .with_attribute(KeyValue::new(SERVICE_INSTANCE_ID, "from-env"))
            .with_service_name("from-env")
            .build();
        let resource = otlp_resource("test", &[Box::new(FixedDetector(detected))]);

        assert_eq!(instance_id(&resource), Some("from-env".to_owned()));
        assert_eq!(
            resource
                .get(&Key::from_static_str(SERVICE_NAME))
                .map(|value| value.to_string()),
            Some("test".to_owned())
        );
    }

    #[test]
    fn meter_provider_exports_with_service_name() {
        let exporter = InMemoryMetricExporter::default();
        let resource = Resource::builder().with_service_name("test").build();
        let provider = meter_provider(exporter.clone(), resource);

        provider
            .meter("test")
            .u64_counter("requests")
            .build()
            .add(1, &[]);
        provider.force_flush().expect("in-memory export succeeds");

        let finished_metrics = exporter
            .get_finished_metrics()
            .expect("in-memory exporter is readable");
        let resource_metrics = finished_metrics.first().expect("one export happened");
        assert_eq!(
            resource_metrics
                .resource()
                .get(&Key::from_static_str(SERVICE_NAME))
                .map(|value| value.to_string()),
            Some("test".to_owned())
        );
        let metric_names: Vec<_> = resource_metrics
            .scope_metrics()
            .flat_map(ScopeMetrics::metrics)
            .map(|metric| metric.name().to_owned())
            .collect();
        assert_eq!(metric_names, ["requests"]);
    }

    #[test]
    fn pre_configured() {
        let tracing = Tracing::pre_configured(
            "test",
            TelemetryOptions {
                console_log_disabled: false,
                console_log_format: Format::default(),
                file_log_directory: None,
                file_log_rotation_period: None,
                file_log_max_files: None,
                otel_trace_exporter_enabled: true,
                otel_log_exporter_enabled: false,
                otel_metric_exporter_enabled: true,
            },
        );

        assert!(tracing.otlp_trace_settings.is_enabled());
        assert!(tracing.otlp_log_settings.is_disabled());
        assert!(tracing.otlp_metric_settings.is_enabled());
    }
}
