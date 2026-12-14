# ferrisound-esp32-reader

Firmware for [ferrisound](https://github.com/mikedevnull/ferrisound) tag readers:
an ESP32 with an MFRC522 RFID module. Put a tag on the reader, and the reader tells
the ferrisound server, which then plays the tag's card.

> [!WARNING]
> First draft. It compiles, but hasn't run on hardware yet, and settings can't be saved
> on the device yet. See [Status](#status).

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
the server's `docs/reader-protocol.md`). Until they can be stored on the device, give
them at build time:

```sh
export FERRISOUND_WIFI_SSID="MyWiFi"
export FERRISOUND_WIFI_PASSWORD="..."
export FERRISOUND_SERVER_URL="http://192.168.1.10:8080"
export FERRISOUND_READER_TOKEN="fs_..."
cargo run --release
```

Use an IP address in the server URL for now: `.local` names need mDNS, which isn't
implemented yet.

Without these variables, the reader starts the **setup portal**: join the open WiFi
`ferrisound-reader` and open <http://192.168.4.1/>. The form works, but the settings
are only logged for now and not saved.

## Flash from the browser

The latest release can be flashed without any tools at
<https://mikedevnull.github.io/ferrisound-esp32-reader/> (Chrome, Edge or Opera on desktop).
Release binaries contain no settings, so the reader starts the setup portal.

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
| `reporter` | `PUT /api/v1/reader/state` on every change and every 30 s, with retries and backoff (`backoff`) |
| `wifi` | Station mode: joins the configured WiFi and reconnects |
| `portal` | Access point, DHCP server and setup page, used while there are no settings |
| `config` | Reader settings: from build-time variables for now, flash later |

## Status

Works in the sketch:

- [x] Project setup, CI build, clippy, fmt
- [x] Reading tags, debouncing, reporting as the protocol describes
- [x] WiFi station mode with reconnect
- [x] Access point with DHCP and a setup form

Still to do:

- [ ] Run on real hardware
- [ ] Store settings in flash (`sequential-storage` on a data partition), restart after saving
- [ ] Captive portal DNS (`edge-captive`), so phones open the setup page by themselves
- [ ] A way back into the portal (button at boot, or after repeated WiFi failures)
- [ ] mDNS for `ferrisound.local` server URLs
- [ ] Status LED (connected, tag read, errors)
- [ ] Host-side unit tests for `tag`, `backoff` and the URL/HTTP parsing (move them into a separate crate)
- [ ] OTA updates

## License

[AGPL-3.0-or-later](LICENSE), like ferrisound.
