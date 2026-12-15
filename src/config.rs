//! Reader settings: WiFi credentials, server URL and token.
//!
//! The setup portal writes them to flash, see [`crate::storage`]. For
//! development they can also be set at build time, see the README.

use core::fmt;

use heapless::String;
use serde::{Deserialize, Serialize};

use crate::reporter::parse_http_url;

/// Everything a reader needs to run. Field sizes follow the WiFi limits and
/// the token format (`fs_...`, 46 characters).
#[derive(Clone, Serialize, Deserialize)]
pub struct ReaderConfig {
    pub wifi_ssid: String<32>,
    pub wifi_password: String<64>,
    /// e.g. `http://192.168.1.10:8080`
    pub server_url: String<128>,
    pub token: String<64>,
}

/// Leaves out the password and token: never log those.
impl defmt::Format for ReaderConfig {
    fn format(&self, f: defmt::Formatter) {
        defmt::write!(
            f,
            "ReaderConfig {{ wifi_ssid: {=str}, server_url: {=str}, token: <redacted> }}",
            self.wifi_ssid.as_str(),
            self.server_url.as_str()
        );
    }
}

impl fmt::Debug for ReaderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReaderConfig")
            .field("wifi_ssid", &self.wifi_ssid)
            .field("server_url", &self.server_url)
            .finish_non_exhaustive()
    }
}

impl ReaderConfig {
    /// Finds settings that can never work, so they aren't stored. Returns a
    /// message for the user.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.wifi_ssid.is_empty() {
            return Err("The WiFi name is missing.");
        }
        // WPA2 needs 8 characters, an empty password means an open network.
        if !self.wifi_password.is_empty() && self.wifi_password.len() < 8 {
            return Err("The WiFi password is too short, it needs at least 8 characters.");
        }
        if parse_http_url(&self.server_url).is_none() {
            return Err("The server URL must look like http://192.168.1.10:8080");
        }
        if self.token.is_empty() {
            return Err("The reader token is missing.");
        }
        Ok(())
    }
}

/// Settings baked in at build time, for development. They take precedence
/// over the stored ones.
pub fn from_build_env() -> Option<ReaderConfig> {
    Some(ReaderConfig {
        wifi_ssid: String::try_from(option_env!("FERRISOUND_WIFI_SSID")?).ok()?,
        wifi_password: String::try_from(option_env!("FERRISOUND_WIFI_PASSWORD")?).ok()?,
        server_url: String::try_from(option_env!("FERRISOUND_SERVER_URL")?).ok()?,
        token: String::try_from(option_env!("FERRISOUND_READER_TOKEN")?).ok()?,
    })
}
