use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThrottleProfile {
    #[default]
    Gentle,
    Balanced,
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeBudget {
    pub min_scan_interval: Duration,
    pub max_read_per_file: u64,
    pub payload_bytes: usize,
    pub drain_duration: Duration,
    pub max_concurrent_routes: usize,
    pub inter_group_delay: Duration,
}

impl ThrottleProfile {
    #[cfg(test)]
    pub const ALL: [ThrottleProfile; 3] = [
        ThrottleProfile::Gentle,
        ThrottleProfile::Balanced,
        ThrottleProfile::Fast,
    ];

    pub fn budget(self) -> RuntimeBudget {
        match self {
            ThrottleProfile::Gentle => RuntimeBudget {
                min_scan_interval: Duration::from_secs(60),
                max_read_per_file: 256 * 1024,
                payload_bytes: 256 * 1024,
                drain_duration: Duration::from_secs(10),
                max_concurrent_routes: 1,
                inter_group_delay: Duration::from_millis(500),
            },
            ThrottleProfile::Balanced => RuntimeBudget {
                min_scan_interval: Duration::from_secs(15),
                max_read_per_file: 1024 * 1024,
                payload_bytes: 512 * 1024,
                drain_duration: Duration::from_secs(30),
                max_concurrent_routes: 2,
                inter_group_delay: Duration::from_millis(100),
            },
            ThrottleProfile::Fast => RuntimeBudget {
                min_scan_interval: Duration::ZERO,
                max_read_per_file: 4 * 1024 * 1024,
                payload_bytes: 900 * 1024,
                drain_duration: Duration::from_secs(120),
                max_concurrent_routes: usize::MAX,
                inter_group_delay: Duration::ZERO,
            },
        }
    }

    pub fn names() -> &'static str {
        "gentle, balanced, fast"
    }
}

impl fmt::Display for ThrottleProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThrottleProfile::Gentle => f.write_str("gentle"),
            ThrottleProfile::Balanced => f.write_str("balanced"),
            ThrottleProfile::Fast => f.write_str("fast"),
        }
    }
}

impl FromStr for ThrottleProfile {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "gentle" => Ok(ThrottleProfile::Gentle),
            "balanced" => Ok(ThrottleProfile::Balanced),
            "fast" => Ok(ThrottleProfile::Fast),
            other => Err(format!(
                "unknown throttle profile {other:?}; choose {}",
                ThrottleProfile::names()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_order_every_resource_limit() {
        let gentle = ThrottleProfile::Gentle.budget();
        let balanced = ThrottleProfile::Balanced.budget();
        let fast = ThrottleProfile::Fast.budget();

        assert!(gentle.min_scan_interval > balanced.min_scan_interval);
        assert!(balanced.min_scan_interval > fast.min_scan_interval);
        assert!(gentle.max_read_per_file < balanced.max_read_per_file);
        assert!(balanced.max_read_per_file < fast.max_read_per_file);
        assert!(gentle.payload_bytes < balanced.payload_bytes);
        assert!(balanced.payload_bytes < fast.payload_bytes);
        assert!(gentle.drain_duration < balanced.drain_duration);
        assert!(balanced.drain_duration < fast.drain_duration);
        assert!(gentle.max_concurrent_routes < balanced.max_concurrent_routes);
        assert!(balanced.max_concurrent_routes < fast.max_concurrent_routes);
    }

    #[test]
    fn profile_names_round_trip() {
        for profile in ThrottleProfile::ALL {
            assert_eq!(profile.to_string().parse(), Ok(profile));
        }
        assert!("turbo".parse::<ThrottleProfile>().is_err());
    }
}
