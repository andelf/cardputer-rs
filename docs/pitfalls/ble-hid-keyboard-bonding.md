# BLE HID Keyboard Bonding Pitfalls

## Scope

This note records the bring-up pitfalls found while making the Cardputer-Adv BLE keyboard demo actually pair and type on a desktop host:

- [src/bin/ble_keyboard_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/ble_keyboard_demo.rs:1)

The main symptoms looked like a generic BLE handshake problem at first, but the failures actually came from several smaller issues in sequence.

## Observable Failure

The early BLE keyboard versions showed this pattern on hardware:

- the host could see the device and attempt to connect
- the device UI moved into a live or connected state
- the host never exposed a usable keyboard
- pairing logs consistently ended with:

```text
Link encrypted!
Peer sent PairingFailed: UnspecifiedReason
```

After pairing finally started working, a second issue appeared:

- typed letters always arrived as uppercase

That second symptom looked like a stuck modifier problem.

## Root Cause

### 1. Connected state and usable HID state are two different milestones

The first misleading point was UI state naming.

`accept()` plus `with_attribute_server()` only means:

- BLE link is up
- GATT server is attached

That still sits before a host has accepted the device as a bonded HID keyboard. A BLE keyboard can therefore look connected on-device while the desktop still rejects the secure HID path.

## 2. The peripheral address must be a valid static random address

One of the biggest practical failures came from the peripheral address value.

The demo originally used:

```rust
Address::random([0xA6, 0x53, 0x34, 0x12, 0xCD, 0x10])
```

The working version switched to the same address pattern used by the official `trouble` bonding example:

```rust
Address::random([0xFF, 0x8F, 0x08, 0x05, 0xE4, 0xFF])
```

That mattered because the failure happened after encryption, during the identity / bonding part of SMP. Once the address was changed to a clean static-random form, host pairing started to succeed.

## 3. Bonding needs persisted storage, not only `set_bondable(true)`

The next issue was assuming that this was enough:

- HID characteristics with `permissions(encrypted)`
- `conn.raw().set_bondable(true)`

The stable implementation needed the full official `trouble` bonding flow:

- restore previously saved `BondInformation` from flash on startup
- call `stack.add_bond_information(...)`
- save the new bond on `GattConnectionEvent::PairingComplete`
- clear the stored record on pairing failure so the next attempt starts from a clean state

Without that storage layer, repeated host attempts were easy to poison with stale pairing state.

## 4. Character decoding and physical Shift tracking are separate layers

The uppercase-only bug came from mixing two valid mechanisms:

- the keyboard driver already tracks physical `Shift` press and release
- the BLE encoder also injected `Shift` again when it saw uppercase characters like `'A'`

That duplicated the modifier effect.

The fix was:

- keep modifier reporting driven by physical key events
- make `encode_ascii()` choose only the HID usage code
- leave case and symbol layer selection to the physical modifier state already maintained by the keyboard path

## What Misled The Investigation

These facts made the problem look like a single opaque pairing bug:

- the host could discover the device
- advertising and connection worked
- ATT MTU negotiation succeeded
- encryption succeeded
- the failure reason from the peer was only `UnspecifiedReason`

That log pattern strongly suggested a deep handshake failure, but the final fix came from cleaning up several app-layer details around identity, bond state, and HID key encoding.

## Practical Fix

The working BLE keyboard implementation in this repo now follows these rules:

1. Use HID characteristics with `permissions(encrypted)`
2. Use a valid static random BLE peripheral address
3. Persist `BondInformation` in flash and restore it on boot
4. Clear stale stored bond state after failed pairing attempts
5. Treat physical modifier events and character-to-usage encoding as separate layers

## Practical Rule

For BLE HID keyboard work in this repo:

- treat `Connected` and `Paired` as separate states
- treat BLE identity address choice as part of security bring-up
- treat bond storage as required behavior for host compatibility
- keep modifier state source-of-truth in one place only

This class of bugs looks like one handshake problem in logs, but the stable solution is a full stack of small correctness details.
