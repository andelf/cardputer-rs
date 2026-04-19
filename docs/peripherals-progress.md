# Peripherals Progress

## Overview

This file tracks the implementation status of the main onboard peripherals and support layers in this repository.

Status labels:

- `Done`: usable demo or library support exists and has been validated on hardware
- `In Progress`: basic bring-up works, but the interface or implementation still needs cleanup
- `Planned`: not implemented yet in the current Rust project

## Display

- Status: `Done`
- Hardware: `ST7789V2`, `240x135`, SPI on `GPIO33..38`
- Current capability:
  - backlight control
  - solid color test
  - text and primitive drawing with `embedded-graphics`
  - reusable custom display model in [src/display.rs](/Users/mono/Elec/ESP/cardputer-rs/src/display.rs:1)
  - all active demos now use `ColorInversion::Inverted`
- Related files:
  - [src/display.rs](/Users/mono/Elec/ESP/cardputer-rs/src/display.rs:1)
  - [src/bin/display_colors.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/display_colors.rs:1)
  - [src/bin/display_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/display_demo.rs:1)
  - [docs/pitfalls/display-bringup.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/display-bringup.md:1)
- Known issues:
  - most examples still duplicate display init instead of sharing one board-level constructor
  - UI layout logic currently lives inside examples
- Next step:
  - expose one shared `build_display` helper from the library and move example-specific layout code out of peripheral bring-up

## Backlight

- Status: `Done`
- Hardware: `GPIO38`
- Current capability:
  - blinking test
  - always-on backlight in display demos
- Related files:
  - [src/bin/backlight_blink.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/backlight_blink.rs:1)
- Known issues:
  - backlight control is not yet wrapped in a dedicated library type
- Next step:
  - add a tiny `Backlight` helper in the library and reuse it across display/audio demos

## I2C Bus

- Status: `Done`
- Hardware: shared bus on `GPIO8/9`
- Current capability:
  - address scan with `i2cdetect`-style output
  - verified devices present on the board bus
- Related files:
  - [src/bin/i2c_scan.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/i2c_scan.rs:1)
- Known issues:
  - bus ownership and peripheral split are still handled ad hoc inside examples
- Next step:
  - define a small board support constructor that returns typed handles for shared I2C consumers

## Keyboard

- Status: `Done`
- Hardware: `TCA8418`, I2C address `0x34`, interrupt line `GPIO11`
- Current capability:
  - register-level init
  - key event polling
  - Cardputer matrix remap
  - modifier tracking
  - screen demo for text input and event display
- Related files:
  - [src/keyboard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/keyboard.rs:1)
  - [src/bin/keyboard_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/keyboard_demo.rs:1)
  - [docs/pitfalls/keyboard-bringup.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/keyboard-bringup.md:1)
- Known issues:
  - current driver uses polling only
  - no key repeat / debounce policy layer
- Next step:
  - add optional interrupt-driven wakeup and a higher-level input component

## Audio Codec / Mic Input

- Status: `In Progress`
- Hardware: `ES8311` on I2C plus I2S capture on `GPIO41/43/46`
- Current capability:
  - codec init for microphone path
  - codec init for speaker path
  - microphone gain and output volume helpers
  - raw waveform monitor
  - WAV header generation helpers
- Related files:
  - [src/audio.rs](/Users/mono/Elec/ESP/cardputer-rs/src/audio.rs:1)
  - [src/bin/audio_record_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_demo.rs:1)
  - [docs/pitfalls/audio-record-play-ram.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/audio-record-play-ram.md:1)
  - [docs/pitfalls/sdcard-raw-handle-lifetime.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/sdcard-raw-handle-lifetime.md:1)
- Known issues:
  - audio codec support is focused on capture bring-up
  - integrated record/play mode still rebuilds transports in the example instead of through a shared session API
- Next step:
  - add a reusable audio session API that separates codec init, record, and playback roles
  - preserve the validated time-sliced record/play transport model while moving it into the library

## Audio Recording To SD

- Status: `In Progress`
- Current capability:
  - known-good auto-record WAV demo
  - key-triggered RAM recording demo
  - key-triggered double-buffer stream-to-SD demo
  - RAM-only integrated record-and-play validation demo
  - SD-backed integrated record-stream-plus-playback demo
- Related files:
  - [src/bin/audio_record_wav.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav.rs:1)
  - [src/bin/audio_record_wav_key.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav_key.rs:1)
  - [src/bin/audio_record_wav_stream.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav_stream.rs:1)
  - [src/bin/audio_record_play_ram.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_play_ram.rs:1)
  - [src/bin/audio_record_stream_play_sd.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_stream_play_sd.rs:1)
  - [docs/pitfalls/audio-key-recording.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/audio-key-recording.md:1)
  - [docs/pitfalls/audio-record-play-ram.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/audio-record-play-ram.md:1)
  - [docs/pitfalls/audio-recording-format-mismatch.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/audio-recording-format-mismatch.md:1)
  - [docs/pitfalls/sdcard-raw-handle-lifetime.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/sdcard-raw-handle-lifetime.md:1)
- Current capability detail:
  - `audio_record_wav`: record to RAM, save after stop
  - `audio_record_wav_key`: key start/stop, record to RAM, save after stop
  - `audio_record_wav_stream`: two-buffer capture, writer task appends to the same WAV file continuously
  - `audio_record_play_ram`: record to RAM, play back from RAM in the same binary
  - `audio_record_stream_play_sd`: stream to WAV, browse saved files, play selected file
- Known issues:
  - the three demos still duplicate a lot of audio/session/UI setup
  - stream demo UI and key demo UI are separate implementations
  - the stream demo still needs broader endurance testing
- Next step:
  - extract a shared recording session layer and keep the demos as thin frontends

## SD Card / FAT32

- Status: `Done`
- Hardware: SPI SD on `GPIO12/14/39/40`
- Current capability:
  - card mount
  - directory listing
  - file create / append / delete
  - info demo
  - WAV file output for audio capture
- Related files:
  - [src/sdcard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/sdcard.rs:1)
  - [src/bin/sdcard_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/sdcard_demo.rs:1)
  - [src/bin/sdcard_info.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/sdcard_info.rs:1)
  - [docs/pitfalls/sdcard-raw-handle-lifetime.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/sdcard-raw-handle-lifetime.md:1)
- Known issues:
  - `FixedTimeSource` uses a fixed timestamp
  - file naming and sequence logic is duplicated in multiple audio examples
  - raw-handle helpers are easy to misuse when mixing `Volume`/`Directory` wrappers with `RawVolume`/`RawDirectory`
- Next step:
  - centralize sequence allocation and optional RTC-backed timestamps in the library
  - replace raw-handle convenience helpers with ownership-safe APIs

## Battery ADC

- Status: `Done`
- Hardware: `GPIO10`
- Current capability:
  - calibrated `ADC1` battery voltage readout
  - official-compatible `0..100%` battery level mapping
  - framebuffer battery UI demo
- Related files:
  - [src/battery.rs](/Users/mono/Elec/ESP/cardputer-rs/src/battery.rs:1)
  - [src/bin/battery_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/battery_demo.rs:1)
- Known issues:
  - current implementation shows voltage and estimated level only
  - charging status is not exposed through the currently verified software path
- Next step:
  - add a reusable status-bar battery widget and low-battery policy helper

## IMU

- Status: `Done`
- Hardware: `BMI270` on shared I2C `GPIO8/9`
- Current capability:
  - chip initialization and config upload
  - accelerometer / gyroscope / temperature readout
  - raw-data visualization
  - `Kalman` filtered demo
  - framebuffer-based low-flicker rendering
- Related files:
  - [src/imu/mod.rs](/Users/mono/Elec/ESP/cardputer-rs/src/imu/mod.rs:1)
  - [src/bin/imu_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/imu_demo.rs:1)
  - [src/bin/imu_demo_kalman.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/imu_demo_kalman.rs:1)
- Known issues:
  - filtering and UI are still example-local
  - no gesture or wakeup policy layer yet
- Next step:
  - extract reusable filter and motion-event helpers from the demos

## IR TX

- Status: `Planned`
- Hardware: `GPIO44`
- Current capability:
  - pin is documented
- Known issues:
  - no driver or demo exists
- Next step:
  - determine target protocol scope and add a minimal transmit test

## Bluetooth

- Status: `In Progress`
- Hardware: `ESP32-S3` built-in radio
- Current capability:
  - Wi-Fi demos are already validated on the same radio stack
  - `BLE HID` keyboard peripheral demo now pairs and types on host hardware
  - validated Cardputer keyboard path feeds standard 8-byte HID keyboard reports
  - encrypted HID characteristics plus persisted bond restore/save flow
  - advertising / connected / paired state UI
- Related files:
  - [src/bin/ble_keyboard_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/ble_keyboard_demo.rs:1)
  - [docs/pitfalls/ble-hid-keyboard-bonding.md](/Users/mono/Elec/ESP/cardputer-rs/docs/pitfalls/ble-hid-keyboard-bonding.md:1)
- Known issues:
  - current demo is focused on keyboard transport and pairing behavior
  - host-side coverage still needs broader testing across more desktop and mobile platforms
  - bond management is still example-local instead of library-level
- Next step:
  - extract reusable BLE HID and bond-storage helpers into the library
  - add a second BLE example such as UART or media keys on top of the same session model
  - radio coexistence strategy with Wi-Fi has not been exercised
- Next step:
  - validate BLE keyboard behavior on hardware
  - add bonding and reconnect flow
  - then expand to BLE UART or media-key workflows

## Library Structure Notes

- The library already has useful low-level modules:
  - [src/audio.rs](/Users/mono/Elec/ESP/cardputer-rs/src/audio.rs:1)
  - [src/display.rs](/Users/mono/Elec/ESP/cardputer-rs/src/display.rs:1)
  - [src/keyboard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/keyboard.rs:1)
  - [src/sdcard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/sdcard.rs:1)
- The current examples still carry a large amount of repeated board wiring and peripheral session setup.
- The next maintainability milestone is to move shared bring-up into the library and keep `src/bin/*` focused on behavior and UI.

## Project Process Notes

- Status: `Done`
- Current capability:
  - local reference paths for board docs, official examples, codec references, and research notes are documented in [AGENTS.md](/Users/mono/Elec/ESP/cardputer-rs/AGENTS.md:1)
- Known issues:
  - those references are documented, while the code still does not centralize enough reusable board helpers
- Next step:
  - keep `AGENTS.md` aligned with the board bring-up workflow and add any newly verified local references there
