# ferrisound-esp32-reader

Firmware for [ferrisound](https://github.com/mikedevnull/ferrisound) tag readers:
an ESP32 with an MFRC522 RFID module. Put a tag on the reader, and the reader tells
the ferrisound server, which then plays the tag's card.

> [!WARNING]
> First draft. It compiles, but hasn't run on hardware yet. See [Status](#status).

Stack: Rust (`no_std`) · [esp-hal](https://github.com/esp-rs/esp-hal) · esp-rtos/embassy ·
esp-radio · embassy-net · [picoserve](https://crates.io/crates/picoserve) ·
[mfrc522](https://crates.io/crates/mfrc522)

## Hardware

- ESP32-DevKitC V4 (ESP32-WROOM-32E)
- MFRC522 module ("RC522"), 3.3 V only

| MFRC522 | ESP32 | Note |
|---|---|---|
| SDA (NSS) | GPIO5 | chip select |
| SCK | GPIO18 | VSPI |
| MOSI | GPIO23 | VSPI |
| MISO | GPIO19 | VSPI |
| IRQ | not connected | the reader polls |
| GND | GND | |
| RST | GPIO22 | |
| 3.3V | 3V3 | **not 5 V** |

The pins are set in `src/bin/main.rs`.

## Development

Requirements: the Xtensa Rust toolchain via [espup](https://github.com/esp-rs/espup) and
[espflash](https://github.com/esp-rs/espflash).

```sh
cargo install espup espflash
espup install                # installs the `esp` toolchain, see rust-toolchain.toml
source ~/export-esp.sh       # in every new shell, puts the Xtensa linker on PATH
```

Build and flash with the board connected over USB:

```sh
cargo build --release
cargo run --release          # flash, then show the defmt log (espflash monitor)
```

Log levels are set with `DEFMT_LOG` in `.cargo/esp-config.toml`.

### Settings

A reader needs four settings: WiFi name and password, server URL and reader token (see
the server's `docs/reader-protocol.md`).

Without settings, the reader starts the **setup portal**: join the open WiFi
`ferrisound-reader` and open <http://192.168.4.1/>. After saving, the reader keeps the
settings in flash, restarts and joins your WiFi. They survive restarts and firmware
updates, as long as the flash isn't erased. They are stored unencrypted.

Use an IP address or a DNS name in the server URL for now: `.local` names need mDNS, which
isn't implemented yet.

`https://` URLs work (TLS 1.3 only), but the reader **doesn't check the server's
certificate yet**: the connection is encrypted, but someone in your network could pretend to
be the server and read the reader token. The setup page shows a warning.

#### Checking the server

On every boot, once it is on the WiFi, the reader checks its settings before it reports
anything: `GET /api/info` (is this a ferrisound server?) and `GET /api/v1/reader/me` with
the token (is the token accepted?). On success it logs `connected as <label>`, the reader's
name in ferrisound.

If the settings are wrong, the reader opens the setup portal again and shows what is wrong:

| Message | Meaning |
|---|---|
| Not a ferrisound server (or older than 0.2) | The URL points to something else, or the server is too old to answer `/api/info` |
| Server version not supported by this firmware | The server doesn't speak reader API `1` |
| Token rejected | The token was typed wrong, regenerated, or the reader was deleted in ferrisound |
| This reader isn't allowed on the server | The server knows the token, but refuses the reader |
| The secure connection failed | `https://` for a plain HTTP server, or a server without TLS 1.3 |
| The server gave an unexpected answer (HTTP …) | For example a redirect: check the URL, maybe it needs `https://` |

The portal fills in the WiFi name and server URL. It never shows the stored WiFi password
and token: leave those fields empty to keep them. The password is only kept while the WiFi
name stays the same, and the token only while the server URL stays the same, so nobody who
joins the open setup WiFi can send the stored token to another server.

Press **EN/RESET** to leave the portal and try the same settings again. With stored settings,
the reader also does that by itself when nobody uses the setup page: after 10 minutes, then
20, 40 and at most 60 minutes, until the check passes, new settings are saved or the reader
is power cycled. An open setup page keeps it waiting.

A server that can't be reached (no DNS answer, connection refused, timeout, `5xx`) is **not**
a setup error: the reader keeps retrying with backoff and keeps its settings, so readers that
start before the server, for example after a power cut, come up by themselves.

#### Back into the portal

Hold the **BOOT** button for 3 seconds while the reader runs to open the setup portal. Don't
hold it while pressing EN/RESET or plugging in: that starts the ESP32's ROM bootloader
instead of the firmware.

The settings can also be erased over USB:

```sh
espflash erase-parts --partition-table partitions.csv settings
```

For development, the settings can also be given at build time. They then take precedence
over the stored ones, and the portal can't change them: if the server check fails, the reader
only logs the error.

```sh
export FERRISOUND_WIFI_SSID="MyWiFi"
export FERRISOUND_WIFI_PASSWORD="..."
export FERRISOUND_SERVER_URL="http://192.168.1.10:8080"
export FERRISOUND_READER_TOKEN="fs_..."
cargo run --release
```

The settings live in their own partition, see `partitions.csv`. `cargo run` flashes that
table. When calling `espflash flash` directly, add `--partition-table partitions.csv`,
otherwise settings can't be saved.

## Flash from the browser

The latest release can be flashed without any tools at
<https://mikedevnull.github.io/ferrisound-esp32-reader/> (Chrome, Edge or Opera on desktop).
Release binaries contain no settings, so a new reader starts the setup portal. To set up a
reader again, flash it and choose to erase the device.

## Releases

Releases are made with [release-please](https://github.com/googleapis/release-please). It
reads the [conventional commit](https://www.conventionalcommits.org/) messages on `main` and
keeps a release PR open that bumps the version in `Cargo.toml` and updates `CHANGELOG.md`.
Merging that PR tags the release. `.github/workflows/release.yml` then builds the firmware,
attaches the merged flash image (`.bin`, flash at offset 0) and the ELF to the GitHub
Release, and deploys the web flasher in `web/` to GitHub Pages.

## How it works

| Module | Task |
|---|---|
| `rfid` | Polls the MFRC522 every 100 ms, debounces removals (`tag::Debouncer`) and publishes the current tag |
| `server_check` | On boot: `GET /api/info` and `GET /api/v1/reader/me`, retried while the server can't be reached |
| `reporter` | `PUT /api/v1/reader/state` on every change and every 30 s, with retries and backoff (`backoff`) |
| `http` | Minimal HTTP/1.1 client, HTTP or HTTPS (`embedded-tls`) |
| `wifi` | Station mode: joins the configured WiFi and reconnects |
| `boot` | Decides between station mode and portal; restarts into the portal, keeping the reason in RTC memory |
| `button` | BOOT button held for 3 s: back into the portal |
| `portal` | Access point, DHCP server and setup page with the last error. Stores the settings and restarts |
| `config` | Reader settings and their checks, build-time settings |
| `storage` | Keeps the settings in the `settings` flash partition (`sequential-storage`) |

## Status

Works in the sketch:

- [x] Project setup, CI build, clippy, fmt
- [x] Reading tags, debouncing, reporting as the protocol describes
- [x] WiFi station mode with reconnect
- [x] Access point with DHCP and a setup form
- [x] Settings stored in flash, restart after saving
- [x] Server URL and token checked on boot, setup errors shown in the portal
- [x] Back into the portal with the BOOT button

Still to do:

- [ ] Run on real hardware
- [ ] Captive portal DNS (`edge-captive`), so phones open the setup page by themselves
- [ ] Back into the portal after repeated WiFi failures
- [ ] mDNS for `ferrisound.local` server URLs
- [ ] Check the server certificate for `https://` (built-in public CA roots, later an own CA)
- [ ] Status LED (connected, tag read, errors)
- [ ] Host-side unit tests for `tag`, `backoff` and the URL/HTTP parsing (move them into a separate crate)
- [ ] OTA updates

## License

[AGPL-3.0-or-later](LICENSE), like ferrisound.
