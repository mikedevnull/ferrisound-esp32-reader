//! Tag UIDs and debouncing of the raw scan results.

use core::fmt;

/// Longest UID an ISO 14443A tag can have (triple size).
pub const MAX_UID_LEN: usize = 10;

/// Number of failed reads in a row before a tag counts as removed.
///
/// With a scan every 100 ms this is about half a second.
pub const MISSES_BEFORE_REMOVAL: u8 = 5;

/// UID of a tag, in the byte order the RFID module returns.
#[derive(Clone, PartialEq, Eq)]
pub struct TagUid(heapless::Vec<u8, MAX_UID_LEN>);

impl TagUid {
    /// Returns `None` for an empty UID or one longer than [`MAX_UID_LEN`].
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        heapless::Vec::from_slice(bytes).ok().map(Self)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Upper-case hex, two digits per byte, e.g. `04E19C77`, as the protocol expects.
impl fmt::Display for TagUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02X}"))
    }
}

impl fmt::Debug for TagUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TagUid({self})")
    }
}

impl defmt::Format for TagUid {
    fn format(&self, f: defmt::Formatter) {
        defmt::write!(f, "{=[u8]:02X}", self.as_bytes());
    }
}

/// Turns raw scan results into a stable "which tag is on the reader" state.
///
/// - The first scan always produces a state, so the reporter can start.
/// - A tag that appears is reported immediately.
/// - A tag only counts as removed (or replaced) after
///   [`MISSES_BEFORE_REMOVAL`] scans in a row didn't see it. This also keeps
///   the current tag if several tags lie on the reader.
#[derive(Default)]
pub struct Debouncer {
    /// `None` until the first scan.
    current: Option<Option<TagUid>>,
    misses: u8,
}

impl Debouncer {
    pub const fn new() -> Self {
        Self {
            current: None,
            misses: 0,
        }
    }

    /// Feeds one scan result. Returns the new state if it changed.
    pub fn update(&mut self, seen: Option<TagUid>) -> Option<Option<TagUid>> {
        let Some(current) = &self.current else {
            self.current = Some(seen.clone());
            return Some(seen);
        };

        if *current == seen {
            self.misses = 0;
            return None;
        }

        if current.is_none() {
            // Nothing was there, now there is a tag: report it right away.
            self.misses = 0;
            self.current = Some(seen.clone());
            return Some(seen);
        }

        self.misses = self.misses.saturating_add(1);
        if self.misses < MISSES_BEFORE_REMOVAL {
            return None;
        }
        self.misses = 0;
        self.current = Some(seen.clone());
        Some(seen)
    }
}
