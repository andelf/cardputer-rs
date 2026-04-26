# ESP32-S3 Native USB Flashing Pitfall

## Scope

This note records the flashing behavior we observed on Cardputer with `espflash` and why the local stable path differs from our earlier USB-reset assumption.

Relevant local configuration:

- [.cargo/config.toml](/Users/mono/Elec/ESP/cardputer-rs/.cargo/config.toml:1)
- [README.md](/Users/mono/Elec/ESP/cardputer-rs/README.md:183)

## Symptom

The board could be flashed repeatedly by M5Burner, while local `cargo run` and manual `espflash` were unstable:

- one attempt succeeded
- the next attempt stopped at `Connecting...`
- the device re-enumerated under a different modem name

## Hardware Fact

Cardputer is an ESP32-S3 native USB board. On macOS it appears as paired `tty.*` / `cu.*` device nodes for the same physical USB CDC interface.

Observed nodes during debugging:

```text
/dev/tty.usbmodem101
/dev/cu.usbmodem101
/dev/tty.usbmodemb0de9150f3001
/dev/cu.usbmodemb0de9150f3001
```

The important distinction in practice was the modem name that stayed stable across successful flashes, not `tty` versus `cu` by itself.

## Current Verified Fix

The stable local runner is:

```toml
runner = "espflash flash --chip esp32s3 --baud 1500000 --before default-reset --after hard-reset --port /dev/tty.usbmodem101"
```

This matches the successful M5Burner-style path:

- fixed port: `/dev/tty.usbmodem101`
- baud: `1500000`
- `--before default-reset`
- `--after hard-reset`

## Confirmed Local Result

This exact command completed successfully:

```bash
espflash flash \
  --chip esp32s3 \
  --baud 1500000 \
  --before default-reset \
  --after hard-reset \
  --port /dev/tty.usbmodem101 \
  target/xtensa-esp32s3-none-elf/debug/gps_sd_jsonl_demo
```

Observed output:

```text
Serial port: '/dev/tty.usbmodem101'
Connecting...
Using flash stub
...
Flashing has completed!
```

## Why The Earlier USB-Reset Theory Changed

An earlier local fix used:

```toml
runner = "espflash flash --chip esp32s3 --before usb-reset --after watchdog-reset"
```

That path did succeed on some turns, especially when the board was already sitting in a good bootloader state. Later runs showed a stronger fact:

- `usb-reset` on the long `usbmodemb0de...` node still failed
- the same firmware flashed reliably through `/dev/tty.usbmodem101` with `default-reset`

So the working local rule is now anchored on the successful `101` path, and the earlier `usb-reset/watchdog-reset` conclusion is kept only as historical context from a narrower set of trials.

## Practical Rule

For this Cardputer setup:

- build with `cargo build`
- flash through `/dev/tty.usbmodem101`
- use `default-reset` and `hard-reset`
- keep `1500000` baud

When `cargo run` is used, it should inherit that same runner from `.cargo/config.toml`.

Port names are machine-specific. On a different host, check the active modem node first, for example with `ls /dev/tty.usbmodem*`, and update the runner accordingly.

## Manual Recovery Path

If the stable `101` port is missing or the board is stuck in a bad USB state:

1. Power off the Cardputer side switch
2. Hold `G0`
3. Plug USB back in or power the board on
4. Release `G0`
5. Wait for `/dev/tty.usbmodem101`
6. Run the flash command again

## Follow-Up Technical Item

There is still a separate product issue worth fixing in firmware: initialize `UsbSerialJtag` early so the device keeps a stable USB Serial/JTAG path while the app is running. That improvement targets repeat flashing ergonomics. The runner change above targets the current host-side flashing path and is already verified.
