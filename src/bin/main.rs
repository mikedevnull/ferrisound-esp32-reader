#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

use defmt::{error, info, warn};
use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig, Pull};
use esp_hal::rng::Rng;
use esp_hal::spi::Mode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_println as _;
use ferrisound_esp32_reader::boot::{self, BootMode, PortalReason};
use ferrisound_esp32_reader::storage::SettingsStorage;
use ferrisound_esp32_reader::{
    button, config, mk_static, portal, reporter, rfid, server_check, wifi,
};

extern crate alloc;

// This creates a default app-descriptor required by the esp-idf bootloader.
// For more information see: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html#application-description>
esp_bootloader_esp_idf::esp_app_desc!();

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    // generator version: 2.0.0
    // generator parameters: -o esp32 -o esp32-wroom-32e -o unstable-hal -o alloc -o wifi -o embassy -o defmt -o esp-backtrace -o ci

    let hal_config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(hal_config);

    // Strapping pins (GPIO0, 2, 5, 12, 15) are usable, but mind the module's
    // datasheet. GPIO6-11, 16 and 20 belong to the module's flash and can't be used.

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    info!(
        "ferrisound reader {=str} starting",
        env!("CARGO_PKG_VERSION")
    );

    // MFRC522 on VSPI (SPI3), wiring in README.md:
    // SCK=GPIO18, MISO=GPIO19, MOSI=GPIO23, SDA/CS=GPIO5, RST=GPIO22
    let spi = Spi::new(
        peripherals.SPI3,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(1))
            .with_mode(Mode::_0),
    )
    .expect("valid SPI config")
    .with_sck(peripherals.GPIO18)
    .with_miso(peripherals.GPIO19)
    .with_mosi(peripherals.GPIO23);
    let cs = Output::new(peripherals.GPIO5, Level::High, OutputConfig::default());
    let rst = Output::new(peripherals.GPIO22, Level::High, OutputConfig::default());
    spawner.spawn(rfid::task(spi, cs, rst).expect("rfid task free"));

    let controller = esp_radio::wifi::WifiController::new(peripherals.WIFI, Default::default())
        .expect("Failed to initialize Wi-Fi controller");
    let rng = Rng::new();
    let seed = (u64::from(rng.random()) << 32) | u64::from(rng.random());

    let mut storage = SettingsStorage::new(peripherals.FLASH);
    match boot::boot_mode(&mut storage).await {
        BootMode::Station { config, built_in } => {
            info!("using {}", config);
            let config = mk_static!(config::ReaderConfig, config);
            let stack = wifi::start_station(spawner, controller, config, seed);

            // BOOT button on the DevKitC, with an external pull-up as well.
            let button = Input::new(
                peripherals.GPIO0,
                InputConfig::default().with_pull(Pull::Up),
            );
            spawner.spawn(button::task(button).expect("button task free"));

            match server_check::wait_for_server(stack, config).await {
                Ok(label) => {
                    info!("connected as {=str}", label.as_str());
                    boot::clear_idle_restarts();
                    spawner.spawn(reporter::task(stack, config).expect("reporter task free"));
                }
                Err(e) if built_in => {
                    error!(
                        "server check failed: {} ({=str}). The settings are built in: fix them and flash again.",
                        e,
                        e.message()
                    );
                }
                Err(e) => {
                    warn!("server check failed: {}", e);
                    boot::restart_into_portal(PortalReason::CheckFailed(e));
                }
            }
        }
        BootMode::Portal { previous, reason } => {
            info!("starting the setup portal");
            portal::start(spawner, controller, storage, seed, previous, reason);
        }
    }

    loop {
        Timer::after(Duration::from_secs(60)).await;
    }
}
