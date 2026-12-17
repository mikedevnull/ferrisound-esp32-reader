//! The BOOT button (GPIO0 on the DevKitC): held for [`HOLD`] while the reader
//! runs, it restarts the reader into the setup portal.
//!
//! The button can't be held *while* the reader starts: GPIO0 low during a
//! reset starts the ROM bootloader instead of the firmware.

use defmt::info;
use embassy_time::{Duration, with_timeout};
use esp_hal::gpio::Input;

use crate::boot::{PortalReason, restart_into_portal};

/// How long the button must be held.
pub const HOLD: Duration = Duration::from_secs(3);

/// `button` must have a pull-up: the button pulls the pin low.
#[embassy_executor::task]
pub async fn task(mut button: Input<'static>) {
    loop {
        button.wait_for_low().await;
        info!("BOOT button pressed, hold it to open the setup portal");
        if with_timeout(HOLD, button.wait_for_high()).await.is_err() {
            restart_into_portal(PortalReason::Button);
        }
    }
}
