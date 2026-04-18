# Audio Record And Play RAM Pitfalls

## Scope

This note records the bring-up pitfalls found while building the RAM-only integrated record and playback demo:

- [src/bin/audio_record_play_ram.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_play_ram.rs:1)

The goal of this demo was to validate a single-binary record-then-play workflow before moving audio session logic into the library.

## Observable Failure

The first integrated version compiled and flashed, but behavior on hardware exposed two issues:

- the first recording could work while later recordings stopped updating the waveform after a playback pass
- microphone level was extremely small and `peak` stayed around low hundreds such as `188`

Those symptoms showed that the problem sat in transport ownership and analog gain, not in the PCM buffer or UI logic alone.

## Root Cause

### 1. Shared `BCLK/WS` lines cannot be treated as always-on RX and TX transports

The Cardputer-Adv microphone path uses `I2S0 RX` and the speaker path uses `I2S1 TX`, while both paths still share the same audio clock pins:

- `GPIO41` for `BCLK`
- `GPIO43` for `WS`

The first integrated version kept `RX` alive and also created `TX` for playback. That let one pass work, but after playback the next recording no longer received useful samples.

The stable rule for this board is:

- recording transport should own the shared clock pins only while recording
- playback transport should own the shared clock pins only while playing

The working implementation now rebuilds both transports per mode switch:

- `record_once()` creates `I2S0 RX`, records, then drops it
- `play_from_ram()` creates `I2S1 TX`, plays, then drops it

### 2. Cardputer-Adv reference mic init is safe but conservative for capture level

The validated Cardputer-Adv microphone init keeps:

- `SYSTEM_REG14 = 0x10`
- `ADC_REG17 = 0xBF`

That is a stable bring-up point, but it yields a quiet recording level in this repo's capture path.

The practical improvement for the RAM demo was to add explicit gain after microphone init:

- set analog PGA to a stronger configuration with `SYSTEM_REG14 = 0x1A`
- set digital mic gain with `ADC_REG16`

For the current demo, `24 dB` on `ADC_REG16` plus the stronger PGA setting produced a more usable recording level.

## What Misled The Investigation

These facts made the issue look more confusing than it was:

- the first recording could still work
- playback itself worked
- the UI continued to respond to keys
- the waveform code was still running

That combination points toward a hardware-mode handoff problem much more than a pure UI or PCM-buffer bug.

## Practical Fix

For integrated Cardputer-Adv record and playback work in this repo:

1. Build `I2S RX` only when entering record mode
2. Build `I2S TX` only when entering playback mode
3. Drop the active transport when leaving that mode
4. Re-apply microphone gain after returning from speaker mode

## Practical Rule

For future audio session abstractions on this board:

- model record and playback as time-sliced transports
- keep codec mode switches explicit
- keep shared audio clock pins owned by one mode at a time
- treat microphone gain as a board-level tuning point, not a UI-only concern
