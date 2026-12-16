use std::net::IpAddr;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub monitor_interval_minutes: u64,
    pub ssh_connect_timeout_seconds: u64,
    #[serde(rename = "CLOUD_DB_PATH")]
    pub database_path: String,
    pub servers: Vec<IpAddr>,
}

impl Config {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.host.is_empty() {
            return Err("configuration host must not be empty");
        }
        if self.port == 0 {
            return Err("configuration port must be greater than zero");
        }
        if self.monitor_interval_minutes == 0
            || self.monitor_interval_minutes.checked_mul(60).is_none()
        {
            return Err("monitor_interval_minutes must be a positive value that fits in seconds");
        }
        if self.ssh_connect_timeout_seconds == 0 {
            return Err("ssh_connect_timeout_seconds must be greater than zero");
        }
        if self.database_path.trim().is_empty() {
            return Err("configuration CLOUD_DB_PATH must not be empty");
        }
        if self.servers.is_empty() {
            return Err("configuration must contain at least one server");
        }
        Ok(())
    }
}
