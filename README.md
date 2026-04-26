# cardputer-rs

Rust-only bring-up project for the `M5Stack Cardputer-Adv`, targeting the `ESP32-S3FN8` with `esp-hal + embassy`.

## Project layout

- `src/lib.rs`: library entry point
- `src/board.rs`: board bring-up helpers and pin grouping
- `src/display.rs`: shared display initialization
- `src/audio.rs`: `ES8311` and WAV helpers
- `src/keyboard.rs`: `TCA8418` keyboard driver
- `src/sdcard.rs`: `FAT32 / embedded-sdmmc` support
- `src/bin/*`: standalone examples
- `docs/`: pitfalls, progress notes, and backlog

## Current status

Verified capabilities:

- Display:
  - backlight control
  - solid-color cycling
  - text and shape rendering
- I2C:
  - bus scan
  - onboard device address confirmation
- Keyboard:
  - `TCA8418` initialization
  - polled key events
  - Cardputer keymap
- SD card:
  - `FAT32` mount
  - root directory listing
  - create, append, and delete files
- IMU:
  - `BMI270` initialization
  - accelerometer, gyroscope, and temperature reads
  - raw-value display and basic attitude visualization
  - `Kalman` filter example
- Battery:
  - `GPIO10 / ADC1` battery voltage read
  - percentage conversion aligned with the official implementation
  - framebuffer UI without flicker
- Bluetooth:
  - `BLE HID` keyboard advertisement and connection
  - onboard keyboard to standard 8-byte HID report forwarding
  - basic connection-status UI
- Recording:
  - waveform monitor
  - record to RAM and save as WAV
  - key-controlled start/stop recording
  - double-buffered continuous recording to a single WAV file
  - RAM record-and-playback demo
  - SD record, browse, and playback demo
- Playback:
  - continuous sine-wave playback
  - WAV parsing and basic playback path
  - volume control
  - recorded-file playback path

Current Wi-Fi status:

- display path is stable
- `display_wifi_demo` brings up STA configuration and connection status display
- current examples focus on connection bring-up before protocol/business integration

Full peripheral progress is tracked in [docs/peripherals-progress.md](/docs/peripherals-progress.md).

## Board references

Local reference placeholders:

- board notes: `<local-board-docs>/m5stack-cardputer-adv.md`
- official Arduino reference: `<local-reference>/M5Cardputer`
- official factory firmware: `<local-reference>/M5Cardputer-UserDemo`
- additional local references: [AGENTS.md](/AGENTS.md)

Common pins:

- LCD: `GPIO33/34/35/36/37/38`
- I2C shared bus: `GPIO8/9`
- keyboard interrupt: `GPIO11`
- audio I2S: `GPIO41/43/42/46`
- battery ADC: `GPIO10`
- microSD CS: `GPIO12`
- IR TX: `GPIO44`

## Official LoRa + GPS Cap

`Cardputer-Adv` officially supports the `Cap LoRa-1262 / Cap LoRa868` expansion module, SKU `U201`.

Official expansion chips:

- LoRa: `SX1262`
- GPS / GNSS: `ATGM336H-6N @ AT6668`

Official communication interfaces:

- LoRa: `SPI`
- GPS: `UART`, default `115200 8N1`
- GPS data: `NMEA 0183 v4.1`

Official `Cardputer-Adv` expansion pin mapping:

- LoRa reset: `GPIO3`
- LoRa irq: `GPIO4`
- LoRa nss / cs: `GPIO5`
- LoRa busy: `GPIO6`
- LoRa SPI SCK: `GPIO40`
- LoRa SPI MOSI: `GPIO14`
- LoRa SPI MISO: `GPIO39`
- GPS UART TX from board: `GPIO13`
- GPS UART RX to board: `GPIO15`

Relationship to this repository:

- `GPS` is the easier first bring-up target because it uses an independent `UART` path.
- `LoRa` requires handling the shared `SPI` bus.
- `SD` currently uses `SPI2 + GPIO40/14/39`; this should converge to a shared `SPI bus + multiple devices` model.
- `SD` uses `CS = GPIO12`.
- `LoRa` uses `NSS = GPIO5`.
- The correct software model is one shared `SPI` bus with both `SD` and `SX1262` attached.
- `SX1262 NSS` is active low. When only `SD` is used, `GPIO5` still needs to be driven high to keep the LoRa cap from interfering with SD initialization. See `docs/pitfalls/sd-lora-shared-spi-nss.md`.

Expansion pins still to expose in this repository:

- `GPIO3`
- `GPIO4`
- `GPIO5`
- `GPIO6`
- `GPIO13`
- `GPIO15`

Recommended integration order:

1. Expose `GPIO13/15/3/4/5/6` in `src/board.rs`.
2. Add `gps_nmea_demo` to verify the `UART` path and GNSS output.
3. Refactor `SPI2` into a shared-bus model.
4. Add the `SX1262` LoRa bring-up demo.

## Examples

Display and input:

- `backlight_blink`
- `display_colors`
- `display_demo`
- `display_wifi_demo`
- `wifi_httpd_sd_demo`
- `wifi_terminal_demo`
- `wifi_telnet_demo`
- `i2c_scan`
- `keyboard_demo`

Sensors and power:

- `imu_demo`
- `imu_demo_kalman`
- `battery_demo`

Bluetooth:

- `ble_keyboard_demo`

Recording and playback:

- `audio_record_demo`
- `audio_record_wav`
- `audio_record_wav_key`
- `audio_record_wav_stream`
- `audio_record_play_ram`
- `audio_record_stream_play_sd`
- `audio_play_tone`
- `audio_play_wav`
- `audio_inspect_wav`
- `audio_inspect_rec0052`

Storage:

- `sdcard_demo`
- `sdcard_info`

## Build and flash

Build all binaries:

```bash
cargo build --bins
```

Build one example:

```bash
cargo build --bin audio_record_wav
```

Build and run the display + Wi-Fi demo with Wi-Fi credentials:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin display_wifi_demo
```

Telnet server demo:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_telnet_demo
```

HTTP server from SD card:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_httpd_sd_demo
```

Terminal UI demo:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_terminal_demo
```

Flash the selected example through Cargo:

```bash
cargo run --bin audio_record_wav
```

Flash explicitly with `espflash`:

```bash
espflash flash --chip esp32s3 --baud 1500000 --before default-reset --after hard-reset --port /dev/tty.usbmodemXXXX target/xtensa-esp32s3-none-elf/debug/audio_record_wav
```

Serial monitor:

```bash
espflash monitor --chip esp32s3 --port /dev/cu.usbmodemXXXX --monitor-baud 115200 --log-format serial --non-interactive
```

Cardputer uses the ESP32-S3 native USB `USB JTAG/serial debug unit`. The verified local flashing settings are `--before default-reset --after hard-reset --baud 1500000`. Port names are host-specific; run `ls /dev/tty.usbmodem*` and replace `/dev/tty.usbmodemXXXX` with the actual device.

The default `cargo run` path only builds and flashes. Run the serial monitor separately to avoid monitor failures caused by USB re-enumeration after reset.

If flashing reports that the serial port is busy, stop any existing monitor session and rerun `espflash flash`.

If the current firmware leaves USB in a bad state, or automatic reset does not enter download mode, use the M5 manual bootloader flow:

1. Turn off the Cardputer side power switch.
2. Hold the top-side `G0` button.
3. Plug in USB or power the board on again.
4. Release `G0`, then rerun the flash command.

## Development method

Project conventions:

- Preserve hardware equivalence first, then refactor structure.
- Keep validated low-level paths intact.
- The display path currently stays on the validated implementation:
  - `display-interface-spi::SPIInterface`
  - `embedded-hal-bus::spi::ExclusiveDevice`
  - `mipidsi08`
- New examples should live under `src/bin/` first.
- Shared capabilities should move into the library layer, then duplicated example logic can be reduced.

Typical development flow:

1. Bring up one standalone example.
2. Verify behavior on hardware.
3. Move repeated logic into the library.
4. Flash again after refactoring to confirm equivalent behavior.
5. Record pitfalls in `docs/pitfalls` or `docs/backlog.md`.

## Notes

- The repository now covers the core onboard peripherals: display, keyboard, SD, audio, IMU, battery ADC, and the first BLE keyboard example.
- Remaining onboard directions include `IR TX` and fuller `Bluetooth` pairing, bonding, UART, and related examples.
- The most valuable next cleanup is a shared bring-up/session API so `src/bin/*` can become thinner frontends.
