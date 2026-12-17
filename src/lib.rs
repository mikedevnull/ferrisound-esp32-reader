//! Firmware for a ferrisound tag reader: an ESP32 with an MFRC522 RFID module.
//!
//! The reader tells the ferrisound server which tag is on it, as described in
//! the server's `docs/reader-protocol.md`.
//!
//! Tasks and how they talk to each other:
//!
//! ```text
//! boot::boot_mode: station mode with the settings, or the portal
//!
//! station mode:
//!   wifi::station_task ── network stack ──▶ server_check::wait_for_server (in main)
//!                                             │ ok: spawns
//!                                             ▼
//!   rfid::task ──────────TAG──────────▶ reporter::task ──HTTP(S) PUT──▶ ferrisound server
//!   button::task: BOOT held 3 s ─┐
//!   setup error from the check ──┴──▶ boot::restart_into_portal
//!
//! portal::*: without settings, after a setup error or the button. Opens an
//!            access point with a setup page (showing the error), stores the
//!            settings in flash and restarts
//! ```
#![no_std]

extern crate alloc;

pub mod backoff;
pub mod boot;
pub mod button;
pub mod config;
pub mod http;
pub mod portal;
pub mod reporter;
pub mod rfid;
pub mod server_check;
pub mod storage;
pub mod tag;
pub mod wifi;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::watch::Watch;

use crate::tag::TagUid;

/// The tag currently on the reader, after debouncing.
///
/// It stays empty until the first scan is complete, so the reporter doesn't
/// report `null` before it knows (see "When to report" in the protocol).
pub static TAG: Watch<CriticalSectionRawMutex, Option<TagUid>, 1> = Watch::new();

/// Moves a value into a `static`, for resources embassy tasks need forever.
#[macro_export]
macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        STATIC_CELL.uninit().write($val)
    }};
}
