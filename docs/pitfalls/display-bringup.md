# Display Bring-Up Pitfalls

## Board

- Target board: `M5Stack Cardputer-Adv`
- Display controller family: `ST7789V2`-compatible
- Verified working pins:
  - `GPIO38`: backlight
  - `GPIO33`: reset
  - `GPIO34`: DC
  - `GPIO35`: MOSI
  - `GPIO36`: SCK
  - `GPIO37`: CS

## Working Path

The currently working path uses:

- `embedded-graphics`
- `mipidsi 0.8`
- `display-interface-spi`
- `embedded-hal-bus::spi::ExclusiveDevice`

The working example is:

- [src/bin/display_colors.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/display_colors.rs:1)

## What Failed

These earlier approaches compiled and flashed, but did not light the panel:

- Custom SPI display interface built on top of `mipidsi 0.10`
- Board parameters copied directly from `M5GFX`
- Custom ST7789 init sequence derived from `M5GFX`

The main failure mode was:

- backlight on
- firmware running
- panel stayed black

## What Made It Work

The stable differences were:

1. Use `SPIInterface` from `display-interface-spi` instead of a custom command/data wrapper.
2. Hand `CS` ownership to `ExclusiveDevice`.
3. Keep the backlight output alive for the whole program lifetime.
4. Use `display_size(135, 240)` together with `Rotation::Deg90`.
5. Tune `display_offset` for this actual panel batch.

## Backlight Pitfall

This board will look fully dead if backlight ownership is dropped.

Wrong:

```rust
let _ = Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());
```

Correct:

```rust
let _backlight =
    Output::new(peripherals.GPIO38, Level::High, OutputConfig::default());
```

## Offset Pitfall

The display offset is the sensitive board-specific parameter.

Observed states during bring-up:

- `offset=(53, 40)`: panel lights and color cycling works
- `offset=(52, 40)`: under verification for removing a fixed line at the bottom edge

This means the panel fitted on this device differs slightly from the first parameter set we tried.

## M5GFX Mismatch

`M5GFX` is still a strong reference for pinout and controller family, but its internal panel geometry does not map 1:1 to `mipidsi` builder coordinates.

The most important mismatch we saw was:

- `M5GFX`-style values led us toward `52, 40`
- a locally verified older Rust note used `53, 40`

Both are close, and that 1-pixel difference is enough to create visible artifacts.

## Current Recommendation

Use the `display_colors` example as the hardware truth source for the panel.

When the panel shows:

- full-screen color fills
- no fixed edge line
- no clipped first or last row

freeze those exact parameters into the board support library.
