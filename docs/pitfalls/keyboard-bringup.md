# Keyboard Bring-Up Notes

## Board Wiring

- Keyboard controller: `TCA8418`
- Verified I2C address: `0x34`
- Shared bus:
  - `GPIO8`: SDA
  - `GPIO9`: SCL
- Interrupt line:
  - `GPIO11`: keyboard interrupt

The keyboard controller lives on the same I2C bus as the other onboard peripherals.

## Official Reference Path

The current Rust driver follows the register flow and key remap used by the official Cardputer sources:

- `<local-reference>/M5Cardputer/src/utility/Keyboard/Keyboard.cpp`
- `<local-reference>/M5Cardputer/src/utility/Keyboard/KeyboardReader/TCA8418.cpp`
- `<local-reference>/M5Cardputer/src/utility/Keyboard/Keyboard.h`
- `<local-reference>/M5Cardputer/examples/Basic/keyboard/inputText/inputText.ino`
- `<local-reference>/M5Cardputer/examples/Basic/keyboard/singlePress/singlePress.ino`

## Required Init Sequence

The stable sequence for the TCA8418 is:

1. Set `GPIO_DIR_1..3 = 0x00`
2. Set `GPI_EM_1..3 = 0xFF`
3. Set `GPIO_INT_LVL_1..3 = 0x00`
4. Set `GPIO_INT_EN_1..3 = 0xFF`
5. Configure matrix as `7 x 8`
6. Flush stale events
7. Enable `GPI_IEN | KE_IEN` in `REG_CFG`

This matches the official initialization path closely enough for key scanning to work.

## Event Decode

The controller reports one key event byte at a time.

- `bit7 = pressed state`
- `bits0..6 = key index + 1`
- `row = index / 10`
- `col = index % 10`

Cardputer then remaps that raw matrix position into its visible 4x14 keyboard layout:

```rust
let mut col = raw.row * 2;
if raw.col > 3 {
    col += 1;
}
let row = (raw.col + 4) % 4;
```

This remap is the key step that aligns the TCA8418 scan matrix with the printed keycap layout.

## Functional Mapping

The current Rust mapping covers:

- letters
- digits
- common punctuation
- space
- `Tab`
- `Enter`
- `Backspace`
- `Fn`
- `Shift`
- `Ctrl`
- `Alt`
- `Opt`
- `Fn` arrow overlay:
  - `Fn + ;` -> `Up`
  - `Fn + ,` -> `Left`
  - `Fn + .` -> `Down`
  - `Fn + /` -> `Right`
  - `Fn + \`` -> `Esc`

## Current Demo

The integrated screen demo is:

- [src/bin/keyboard_demo.rs](/src/bin/keyboard_demo.rs)

It currently uses polling against the event FIFO and redraws a compact text UI on the display.

## Recommendation

Keep the mapping logic in the library and keep board-specific UI experiments in `src/bin`.

The next upgrade path is:

1. Switch the demo from timed polling to `GPIO11` interrupt-driven wakeup
2. Add a board-level text input component
3. Add long-press and key repeat behavior
