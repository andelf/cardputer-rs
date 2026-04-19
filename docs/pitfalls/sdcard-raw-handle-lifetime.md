# SD Card Raw Handle Lifetime Pitfalls

## Scope

This note records the SD card lifetime bug exposed while building the integrated stream-record-plus-playback demo:

- [src/bin/audio_record_stream_play_sd.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_stream_play_sd.rs:1)
- [src/sdcard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/sdcard.rs:1)

The direct symptom looked like an audio-demo failure, but the root cause sat in the `embedded-sdmmc` handle model.

## Observable Failure

The device panicked very early during browser refresh with:

```text
failed to open SD volume 0: TooManyOpenVolumes
```

The backtrace consistently pointed into:

- [sdcard.rs](/Users/mono/Elec/ESP/cardputer-rs/src/sdcard.rs:84)
- [audio_record_stream_play_sd.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_stream_play_sd.rs:573)
- [audio_record_stream_play_sd.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_stream_play_sd.rs:606)

This happened before any meaningful audio work, so the failure was in SD resource ownership, not in codec or I2S logic.

## Root Cause

### 1. `open_raw_root_dir0()` leaked the `Volume` handle

The original helper was:

- open `Volume 0`
- call `to_raw_volume()`
- open the root dir from that raw volume

That looks harmless, but `embedded-sdmmc` defines `Volume::to_raw_volume(self)` to consume `self` and call `mem::forget(self)`.

That means:

- the `Volume` does not get dropped
- the `VolumeManager` still considers that volume open
- with `MAX_OPEN_VOLUMES = 1`, the next `open_volume(VolumeIdx(0))` fails immediately

This was the critical bug.

### 2. `RawDirectory` and `RawFile` are manual-close handles

`embedded-sdmmc` also treats:

- `RawDirectory`
- `RawFile`

as non-droppable ownership tokens. They must be closed explicitly through the `VolumeManager`.

That makes mixed helper layers risky:

- open a raw handle in one helper
- convert or reuse it elsewhere
- forget to close it

This bug got amplified in the integrated demo because file browsing, WAV probing, recording, and playback all exercised SD access in short succession.

## What Misled The Investigation

These facts made the problem look like an application bug at first:

- the panic appeared inside the new audio demo
- the stack mentioned browser refresh and WAV probing
- the failure happened after successful compile and flash

The key clarification was reading `embedded-sdmmc` itself:

- `Volume::to_raw_volume(self)` leaks the `Volume` on purpose
- `RawDirectory` docs explicitly say it must be closed manually

Once that behavior was confirmed, the panic became fully deterministic and easy to explain.

## Practical Fix

The working fix for this repo is:

1. Avoid `open_raw_root_dir0()` in flows that reopen the same volume frequently
2. Use explicit raw-handle management where needed:
   - `let raw_volume = open_volume0(volume_mgr).to_raw_volume()`
   - `let root_dir = volume_mgr.open_root_dir(raw_volume)?`
   - use the directory / files
   - `close_dir(root_dir)`
   - `close_volume(raw_volume)`
3. Keep record, browser, and playback flows responsible for closing their own raw handles

## Practical Rule

For `embedded-sdmmc` work in this repo:

- treat `to_raw_volume()` as a manual-lifetime boundary
- treat `RawDirectory` and `RawFile` as explicit-close resources
- avoid convenience helpers that hide raw-handle ownership unless the helper also closes those handles
- prefer one of two styles per call path:
  - fully droppable `Volume` / `Directory` / `File`
  - fully explicit `RawVolume` / `RawDirectory` / `RawFile`

Mixed handle styles are where the deepest SD bugs appear.
