//! Shared display conversions and built-in download plans.
use super::engine::{SpeedTestConfig, DEFAULT_DOWNLOAD_URLS};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default, clap::ValueEnum)]
pub enum SpeedUnit {
    #[default]
    #[value(name = "mib")]
    Mebibytes,
    #[value(name = "mb")]
    Megabytes,
    #[value(name = "mbps")]
    Megabits,
}

impl SpeedUnit {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mebibytes => "MiB/s",
            Self::Megabytes => "MB/s",
            Self::Megabits => "Mbps",
        }
    }
    pub fn format(self, bytes_per_second: f64) -> String {
        let factor = match self {
            Self::Mebibytes => 1. / 1048576.,
            Self::Megabytes => 1. / 1000000.,
            Self::Megabits => 8. / 1000000.,
        };
        format!("{:.2}", bytes_per_second * factor)
    }
    pub fn speed(self, bytes_per_second: f64) -> String {
        format!("{} {}", self.format(bytes_per_second), self.label())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum DownloadSource {
    #[default]
    Auto,
    Google,
    Cloudflare,
    Nju,
    Thinkbroadband,
    Multi,
}

impl DownloadSource {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Multi,
        Self::Google,
        Self::Cloudflare,
        Self::Nju,
        Self::Thinkbroadband,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动回退",
            Self::Multi => "多源综合",
            Self::Google => "Google",
            Self::Cloudflare => "Cloudflare",
            Self::Nju => "南京大学",
            Self::Thinkbroadband => "ThinkBroadband",
        }
    }

    pub fn apply(self, c: &mut SpeedTestConfig) {
        let index = match self {
            Self::Auto | Self::Google | Self::Multi => 0,
            Self::Cloudflare => 1,
            Self::Nju => 2,
            Self::Thinkbroadband => 3,
        };
        c.download_url = DEFAULT_DOWNLOAD_URLS[index].to_owned();
        c.download_fallback = self == Self::Auto;
        c.multi_source = self == Self::Multi;
    }

    pub fn from_config(c: &SpeedTestConfig) -> Self {
        if c.multi_source {
            return Self::Multi;
        }
        if c.download_fallback {
            return Self::Auto;
        }
        match DEFAULT_DOWNLOAD_URLS
            .iter()
            .position(|s| *s == c.download_url)
        {
            Some(1) => Self::Cloudflare,
            Some(2) => Self::Nju,
            Some(3) => Self::Thinkbroadband,
            _ => Self::Google,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn units_are_decimal_or_binary_as_labelled() {
        assert_eq!(SpeedUnit::Mebibytes.speed(1048576.), "1.00 MiB/s");
        assert_eq!(SpeedUnit::Megabytes.speed(1048576.), "1.05 MB/s");
        assert_eq!(SpeedUnit::Megabits.speed(1048576.), "8.39 Mbps");
    }
    #[test]
    fn explicit_sources_never_enable_silent_fallback() {
        let mut c = SpeedTestConfig::default();
        for plan in DownloadSource::ALL {
            plan.apply(&mut c);
            assert_eq!(DownloadSource::from_config(&c), plan);
            assert_eq!(c.download_fallback, plan == DownloadSource::Auto);
        }
    }
}
