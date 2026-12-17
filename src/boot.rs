//! Decides on boot whether the reader runs with its settings or opens the
//! setup portal, and restarts into the portal on request.
//!
//! The request to open the portal (and why) is kept in RTC memory, which
//! survives a software reset but not a power cycle. That's enough: after a
//! power cycle, the reader just checks its settings again. So is the number
//! of times the portal gave up waiting for a visit, see [`idle_restarts`].

use defmt::{info, warn};
use esp_hal::system::software_reset;

use crate::config::{self, ReaderConfig};
use crate::server_check::CheckError;
use crate::storage::SettingsStorage;

/// Marks [`PORTAL_REQUEST`] as set by us rather than left over.
const MAGIC: u32 = 0x6665_7272;

/// `[MAGIC, reason]`, see [`PortalReason::to_code`].
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut PORTAL_REQUEST: [u32; 2] = [0; 2];

/// `[MAGIC, count]`: how often the portal restarted without a visit since the
/// last successful check, saved settings or power cycle.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut IDLE_RESTARTS: [u32; 2] = [0; 2];

/// Why the portal was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum PortalReason {
    /// The BOOT button was held.
    Button,
    /// The server check found a setup error.
    CheckFailed(CheckError),
}

impl PortalReason {
    fn to_code(self) -> u32 {
        match self {
            Self::Button => 0,
            Self::CheckFailed(error) => error.to_code(),
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Button),
            code => CheckError::from_code(code).map(Self::CheckFailed),
        }
    }
}

pub enum BootMode {
    /// Join the WiFi and check the server.
    Station {
        config: ReaderConfig,
        /// The settings are from the build environment, so the portal can't
        /// change them.
        built_in: bool,
    },
    /// Open the setup portal.
    Portal {
        /// The stored settings, if there are any.
        previous: Option<ReaderConfig>,
        reason: Option<PortalReason>,
    },
}

/// Finds out what to do on this boot. Clears a portal request, so the next
/// restart uses the settings again.
pub async fn boot_mode(storage: &mut SettingsStorage) -> BootMode {
    let reason = take_portal_request();
    let stored = storage.load().await.unwrap_or_else(|e| {
        warn!("can't load the settings: {}", e);
        None
    });

    if let Some(reason) = reason {
        info!("setup portal requested: {}", reason);
        if config::from_build_env().is_some() {
            warn!("the settings are built in, the portal can't change them");
        }
        return BootMode::Portal {
            previous: stored,
            reason: Some(reason),
        };
    }
    if let Some(config) = config::from_build_env() {
        return BootMode::Station {
            config,
            built_in: true,
        };
    }
    match stored {
        Some(config) => BootMode::Station {
            config,
            built_in: false,
        },
        None => BootMode::Portal {
            previous: None,
            reason: None,
        },
    }
}

/// Restarts the reader into the setup portal.
pub fn restart_into_portal(reason: PortalReason) -> ! {
    info!("restarting into the setup portal: {}", reason);
    // SAFETY: only this function and `take_portal_request` touch the static,
    // never at the same time. `u32` accepts any bit pattern, and the magic is
    // written last, so a reset in between leaves no valid request.
    unsafe {
        let request = &raw mut PORTAL_REQUEST;
        (&raw mut (*request)[1]).write_volatile(reason.to_code());
        (&raw mut (*request)[0]).write_volatile(MAGIC);
    }
    software_reset()
}

fn take_portal_request() -> Option<PortalReason> {
    // SAFETY: called once on boot, before anything else uses the static.
    let [magic, code] = unsafe {
        let request = &raw mut PORTAL_REQUEST;
        let value = request.read_volatile();
        request.write_volatile([0; 2]);
        value
    };
    if magic != MAGIC {
        return None;
    }
    PortalReason::from_code(code)
}

/// How often the portal restarted without a visit since the last successful
/// check, saved settings or power cycle.
pub fn idle_restarts() -> u32 {
    // SAFETY: see `restart_into_portal`; nothing else writes it concurrently.
    let [magic, count] = unsafe { (&raw const IDLE_RESTARTS).read_volatile() };
    if magic == MAGIC { count } else { 0 }
}

/// Restarts the reader from the portal to check the stored settings again,
/// and counts it, so the portal can wait longer next time.
pub fn restart_after_idle() -> ! {
    let count = idle_restarts().saturating_add(1);
    // SAFETY: as in `idle_restarts`.
    unsafe { (&raw mut IDLE_RESTARTS).write_volatile([MAGIC, count]) };
    software_reset()
}

/// Starts counting idle restarts from zero: the settings work, or are new.
pub fn clear_idle_restarts() {
    // SAFETY: as in `idle_restarts`.
    unsafe { (&raw mut IDLE_RESTARTS).write_volatile([0; 2]) };
}
