//! OTLP Metric Exporter Settings.

use super::SettingsToggle;

/// Configure the OpenTelemetry metric exporter.
///
/// Unlike the log and trace subscribers, the metric exporter has no level filter: every instrument
/// recorded through the global meter provider is exported.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum OtlpMetricSettings {
    /// OpenTelemetry metric exporter disabled.
    #[default]
    Disabled,

    /// OpenTelemetry metric exporter enabled.
    Enabled,
}

impl SettingsToggle for OtlpMetricSettings {
    fn is_enabled(&self) -> bool {
        match self {
            Self::Disabled => false,
            Self::Enabled => true,
        }
    }
}

impl<T> From<Option<T>> for OtlpMetricSettings
where
    T: Into<Self>,
{
    fn from(settings: Option<T>) -> Self {
        match settings {
            Some(settings) => settings.into(),
            None => Self::default(),
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn default_is_disabled() {
        assert!(OtlpMetricSettings::default().is_disabled());
    }

    #[test]
    fn from_option() {
        assert!(OtlpMetricSettings::from(Some(OtlpMetricSettings::Enabled)).is_enabled());
        assert!(OtlpMetricSettings::from(Some(OtlpMetricSettings::Disabled)).is_disabled());
        assert!(OtlpMetricSettings::from(None::<OtlpMetricSettings>).is_disabled());
    }
}
