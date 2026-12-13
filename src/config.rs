//! Reader settings: WiFi credentials, server URL and token.
//!
//! TODO: keep the settings in flash (e.g. `sequential-storage` on a data
//! partition found with `esp-bootloader-esp-idf`'s partition API), written
//! by the setup portal. Until then they come from environment variables at
//! build time, see the README.

use core::fmt;

use heapless::String;
use serde::Deserialize;

/// Everything a reader needs to run. Field sizes follow the WiFi limits and
/// the token format (`fs_...`, 46 characters).
#[derive(Clone, Deserialize)]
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

/// Loads the stored settings. `None` means the reader isn't set up yet and
/// should start the setup portal.
pub fn load() -> Option<ReaderConfig> {
    from_build_env()
}

/// Stores settings from the setup portal.
pub fn store(config: &ReaderConfig) {
    // TODO: write to flash, then reboot into station mode.
    defmt::warn!("config::store is not implemented yet, dropping {}", config);
}

/// Settings baked in at build time, for development.
fn from_build_env() -> Option<ReaderConfig> {
    Some(ReaderConfig {
        wifi_ssid: String::try_from(option_env!("FERRISOUND_WIFI_SSID")?).ok()?,
        wifi_password: String::try_from(option_env!("FERRISOUND_WIFI_PASSWORD")?).ok()?,
        server_url: String::try_from(option_env!("FERRISOUND_SERVER_URL")?).ok()?,
        token: String::try_from(option_env!("FERRISOUND_READER_TOKEN")?).ok()?,
    })
}
