# SD and LoRa Shared SPI NSS Pitfall

## Symptom

With the official LoRa/GPS cap attached, SD card initialization can fail with:

```text
CardNotFound
Timed out, trying again..
Got response: 0, trying again..
```

The same failure can appear in `sdcard_demo`, `sdcard_info`, and any GPS + SD logger example.

## Hardware Mapping

The microSD slot and LoRa cap share the same SPI wires:

| Device | SCK | MOSI | MISO | CS / NSS |
| --- | --- | --- | --- | --- |
| microSD | `GPIO40` | `GPIO14` | `GPIO39` | `GPIO12` |
| LoRa `SX1262` | `GPIO40` | `GPIO14` | `GPIO39` | `GPIO5` |

`SX1262` NSS is active-low. Idle/deselected state is high.

## Root Cause

If the LoRa cap is attached and `GPIO5` is left floating or configured incorrectly, the LoRa chip can remain selected or partially active on the shared SPI bus. That can corrupt SD initialization responses and make the SD card look missing.

## Rule

Every program that uses SD while a LoRa cap may be attached must explicitly deselect LoRa before touching the shared SPI bus:

```rust
let _lora_nss = Output::new(peripherals.GPIO5, Level::High, OutputConfig::default());
```

Keep the handle alive for as long as SD owns the SPI bus.

When a program needs both SD and LoRa, model them as two SPI devices on one shared bus:

- SD CS: `GPIO12`
- LoRa NSS: `GPIO5`
- Keep all inactive chip-select lines high.
- Pull only the active device chip-select low during its transaction.

## Confirmed Fix

`gps_sd_jsonl_demo` failed to detect SD with the LoRa/GPS cap attached. After explicitly holding `GPIO5` high, SD initialization succeeded and the logger started appending to `GPSLOG.JSL`.
