//! WiFi station mode: joins the configured network and keeps reconnecting.

use defmt::{info, warn};
use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources};
use embassy_time::{Duration, Timer};
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethodConfig, Config, Interface, WifiController};

use crate::config::ReaderConfig;
use crate::mk_static;

/// Sockets: DHCP, DNS, the reporter's TCP connection, and one spare.
const SOCKETS: usize = 4;

/// Starts the network stack and the WiFi connection, and returns the stack.
pub fn start_station(
    spawner: Spawner,
    controller: WifiController<'static>,
    config: &ReaderConfig,
    seed: u64,
) -> Stack<'static> {
    let (stack, runner) = embassy_net::new(
        Interface::station(),
        embassy_net::Config::dhcpv4(Default::default()),
        mk_static!(StackResources<SOCKETS>, StackResources::new()),
        seed,
    );

    // An empty password means an open network.
    let authentication = if config.wifi_password.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        AuthenticationMethodConfig::Wpa2Personal(
            config
                .wifi_password
                .as_str()
                .try_into()
                .expect("checked length"),
        )
    };
    let station = StationConfig::default()
        .with_ssid(
            config
                .wifi_ssid
                .as_str()
                .try_into()
                .expect("checked length"),
        )
        .with_authentication(authentication);

    spawner.spawn(net_task(runner).expect("net task free"));
    spawner.spawn(station_task(controller, Config::Station(station)).expect("station task free"));

    stack
}

#[embassy_executor::task]
pub async fn net_task(mut runner: Runner<'static, Interface>) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn station_task(mut controller: WifiController<'static>, config: Config) {
    if let Err(e) = controller.set_config(&config) {
        warn!("WiFi config rejected: {}", e);
        return;
    }
    loop {
        info!("connecting to WiFi...");
        match controller.connect_async().await {
            Ok(connected) => {
                info!("WiFi connected to {=str}", connected.ssid.as_str());
                let _ = controller.wait_for_disconnect_async().await;
                warn!("WiFi disconnected");
            }
            Err(e) => {
                warn!("WiFi connection failed: {}", e);
                // TODO: after several failures, offer the setup portal again.
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    }
}
