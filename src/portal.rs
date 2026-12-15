//! Setup portal, used while the reader has no settings.
//!
//! Opens the open access point [`AP_SSID`] at [`AP_IP`], hands out addresses
//! with DHCP and serves a form for WiFi, server URL and token on port 80. Once
//! the settings are stored, the reader restarts and uses them.
//!
//! TODO:
//! - captive portal DNS (`edge-captive`), so phones open the page by themselves
//! - a way back into the portal, e.g. holding a button during boot

use core::net::{Ipv4Addr, SocketAddr};

use defmt::{info, warn};
use edge_dhcp::io::server::run as run_dhcp;
use edge_dhcp::server::{Server, ServerOptions};
use edge_nal::UdpBind;
use edge_nal_embassy::{Udp, UdpBuffers};
use embassy_executor::Spawner;
use embassy_net::{Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::system::software_reset;
use esp_radio::wifi::ap::AccessPointConfig;
use esp_radio::wifi::{Config, Interface, WifiController};
use picoserve::extract::Form;
use picoserve::response::{File, StatusCode};
use picoserve::routing::get_service;

use crate::config::ReaderConfig;
use crate::mk_static;
use crate::storage::SettingsStorage;
use crate::wifi::net_task;

pub const AP_SSID: &str = "ferrisound-reader";
pub const AP_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// Parallel HTTP connections. Browsers open several at once.
const WEB_TASKS: usize = 2;
/// Sockets: embassy-net's own DNS socket (the `dns` feature reserves one per
/// stack), the DHCP server, and one per web task.
const SOCKETS: usize = 2 + WEB_TASKS;

const FORM_HTML: &str = include_str!("portal.html");

/// Time for the browser to receive the response before the reader restarts.
const RESTART_DELAY: Duration = Duration::from_secs(2);

/// Set once new settings are stored.
static RESTART: Signal<CriticalSectionRawMutex, ()> = Signal::new();

type SharedStorage = Mutex<CriticalSectionRawMutex, SettingsStorage>;

pub fn start(
    spawner: Spawner,
    mut controller: WifiController<'static>,
    storage: SettingsStorage,
    seed: u64,
) {
    let (stack, runner) = embassy_net::new(
        Interface::access_point(),
        embassy_net::Config::ipv4_static(StaticConfigV4 {
            address: Ipv4Cidr::new(AP_IP, 24),
            gateway: Some(AP_IP),
            dns_servers: Default::default(),
        }),
        mk_static!(StackResources<SOCKETS>, StackResources::new()),
        seed,
    );

    let ap = AccessPointConfig::default().with_ssid(AP_SSID.try_into().expect("short SSID"));
    if let Err(e) = controller.set_config(&Config::AccessPoint(ap)) {
        warn!("access point config rejected: {}", e);
        return;
    }
    // The controller must stay alive for the access point to keep running.
    mk_static!(WifiController<'static>, controller);
    info!(
        "setup portal: join WiFi '{=str}', open http://{}/",
        AP_SSID, AP_IP
    );

    spawner.spawn(net_task(runner).expect("net task free"));
    spawner.spawn(dhcp_task(stack).expect("dhcp task free"));
    spawner.spawn(restart_task().expect("restart task free"));
    let storage: &'static SharedStorage = mk_static!(SharedStorage, Mutex::new(storage));
    for id in 0..WEB_TASKS {
        spawner.spawn(web_task(id, stack, storage).expect("web task free"));
    }
}

#[embassy_executor::task]
async fn dhcp_task(stack: Stack<'static>) {
    let buffers = UdpBuffers::<1, 1024, 1024, 4>::new();
    let udp = Udp::new(stack, &buffers);
    let mut gateway = [Ipv4Addr::UNSPECIFIED];
    let options = ServerOptions::new(AP_IP, Some(&mut gateway));
    let mut server = Server::<_, 8>::new(|| Instant::now().as_secs(), AP_IP);
    let mut buf = [0u8; 1500];

    loop {
        let mut socket = match udp
            .bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 67))
            .await
        {
            Ok(socket) => socket,
            Err(e) => {
                warn!("DHCP bind failed: {}", e);
                Timer::after(Duration::from_secs(1)).await;
                continue;
            }
        };
        if let Err(e) = run_dhcp(&mut server, &options, &mut socket, &mut buf).await {
            warn!("DHCP server stopped: {}", e);
            Timer::after(Duration::from_secs(1)).await;
        }
    }
}

#[embassy_executor::task(pool_size = WEB_TASKS)]
async fn web_task(id: usize, stack: Stack<'static>, storage: &'static SharedStorage) -> ! {
    // GET and POST must share one route: picoserve answers 405 as soon as the
    // path matches, without trying other routes for the same path.
    let app = picoserve::Router::new().route(
        "/",
        get_service(File::with_content_type(
            File::MIME_HTML,
            FORM_HTML.as_bytes(),
        ))
        .post(move |Form(settings): Form<ReaderConfig>| save(storage, settings)),
    );

    let config = picoserve::Config::const_default();
    let mut rx = [0u8; 1024];
    let mut tx = [0u8; 1024];
    let mut http = [0u8; 2048];

    picoserve::Server::new(&app, &config, &mut http)
        .listen_and_serve(id, stack, 80, &mut rx, &mut tx)
        .await
        .into_never()
}

async fn save(storage: &SharedStorage, settings: ReaderConfig) -> (StatusCode, &'static str) {
    info!("setup portal received {}", settings);
    if let Err(message) = settings.check() {
        return (StatusCode::BAD_REQUEST, message);
    }
    if let Err(e) = storage.lock().await.store(&settings).await {
        warn!("settings not stored: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "The settings could not be saved. Try again, or flash the reader again.",
        );
    }
    RESTART.signal(());
    (
        StatusCode::OK,
        "Saved. The reader restarts now and joins your WiFi; this setup WiFi goes away.",
    )
}

/// Restarts the reader into station mode once settings are stored.
#[embassy_executor::task]
async fn restart_task() {
    RESTART.wait().await;
    info!("restarting with the new settings");
    Timer::after(RESTART_DELAY).await;
    software_reset();
}
