//! Polls the MFRC522 and publishes the debounced tag state to [`crate::TAG`].

use defmt::{info, warn};
use embassy_time::{Duration, Timer};
use embedded_hal_bus::spi::ExclusiveDevice;
use esp_hal::Blocking;
use esp_hal::delay::Delay;
use esp_hal::gpio::Output;
use esp_hal::spi::master::Spi;
use mfrc522::Mfrc522;
use mfrc522::comm::blocking::spi::SpiInterface;

use crate::TAG;
use crate::tag::{Debouncer, TagUid};

/// Time between two scans.
const SCAN_INTERVAL: Duration = Duration::from_millis(100);

/// Owns the RFID module. `cs` is the module's SDA/NSS pin, `rst` its RST pin.
#[embassy_executor::task]
pub async fn task(spi: Spi<'static, Blocking>, cs: Output<'static>, mut rst: Output<'static>) {
    // Hard reset, then let the module's oscillator start.
    rst.set_low();
    Timer::after(Duration::from_millis(10)).await;
    rst.set_high();
    Timer::after(Duration::from_millis(50)).await;

    let device = ExclusiveDevice::new(spi, cs, Delay::new()).expect("CS pin can't fail");
    let mut mfrc522 = match Mfrc522::new(SpiInterface::new(device)).init() {
        Ok(m) => m,
        Err(_) => {
            // TODO: signal the error (LED) and retry instead of giving up.
            warn!("MFRC522 init failed, check the wiring");
            return;
        }
    };

    // The scan below busy-waits on the chip's interrupt flags without a
    // timeout of its own, so with no chip answering it would spin forever and
    // starve every other task (WiFi, DHCP, HTTP). Only scan once the chip
    // identifies itself; a dead SPI bus reads as 0x00 or 0xFF.
    // TODO: signal the error (LED) and retry instead of giving up.
    match mfrc522.version() {
        Ok(v) if v != 0x00 && v != 0xFF => info!("MFRC522 version 0x{=u8:02X}", v),
        Ok(v) => {
            warn!(
                "MFRC522 not answering (version 0x{=u8:02X}), check the wiring; RFID disabled",
                v
            );
            return;
        }
        Err(_) => {
            warn!("MFRC522 version read failed, check the wiring; RFID disabled");
            return;
        }
    }

    let sender = TAG.sender();
    let mut debouncer = Debouncer::new();
    loop {
        // WUPA, not REQA: it also wakes a tag we halted in the previous scan,
        // so a tag lying on the reader answers every time.
        let seen = match mfrc522.wupa() {
            Ok(atqa) => mfrc522
                .select(&atqa)
                .ok()
                .and_then(|uid| TagUid::from_bytes(uid.as_bytes())),
            Err(_) => None,
        };
        if seen.is_some() {
            let _ = mfrc522.hlta();
        }

        if let Some(state) = debouncer.update(seen) {
            match &state {
                Some(uid) => info!("tag on reader: {}", uid),
                None => info!("no tag on reader"),
            }
            sender.send(state);
        }

        Timer::after(SCAN_INTERVAL).await;
    }
}
