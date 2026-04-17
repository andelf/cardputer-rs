# Audio Playback Bring-Up Notes

## Scope

This note records the bring-up issues around the speaker playback demo:

- [src/bin/audio_play_tone.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_play_tone.rs:1)

The codec setup lives in:

- [src/audio.rs](/Users/mono/Elec/ESP/cardputer-rs/src/audio.rs:1)

The main reference path came from the local official `Cardputer-Adv` implementation:

- `/tmp/M5Unified/src/M5Unified.cpp`

## Observable Failure

The early playback demo could:

1. build successfully
2. flash successfully
3. react to the `Enter` key
4. show the `Playing` UI state

The board still produced no audible sound.

That combination narrowed the problem to the audio transport and codec setup, not the input flow or display flow.

## What The Demo Was Sending

The tone data itself was valid and audible:

- `440 Hz`
- `400 ms`
- `16-bit signed PCM`
- duplicated into left and right channels

The original playback path used `16 kHz`.

`440 Hz` sits well inside the audible range, so the failure came from the playback chain configuration.

## Root Cause

The decisive mismatch was between the demo playback configuration and the official `Cardputer-Adv` speaker path.

Two parameters mattered:

1. `ES8311` speaker clock registers
2. `I2S TX` sample rate

The broken version reused a `16 kHz` style codec clock setup that worked for the recording path. The speaker path on this board expects the official playback configuration instead:

- `0x00 = 0x80`
- `0x01 = 0xB5`
- `0x02 = 0x18`
- `0x0D = 0x01`
- `0x12 = 0x00`
- `0x13 = 0x10`
- `0x32 = 0xBF`
- `0x37 = 0x08`

The official speaker config also runs at `48 kHz`.

## Stable Fix

The working setup is:

1. use `I2S1`
2. wire `BCLK=GPIO41`, `WS=GPIO43`, `DOUT=GPIO42`
3. initialize `ES8311` with the official speaker register sequence
4. run playback at `48 kHz`

After aligning both the codec registers and the `I2S` sample rate with the official implementation, the same `440 Hz` tone played correctly.

## Practical Rule

For `Cardputer-Adv` audio playback:

- treat microphone and speaker as two separate codec configurations
- keep the speaker path aligned with the official `48 kHz` setup
- validate `codec registers + I2S port + sample rate` as one bundle

## Next Step

The next useful playback milestone is a `WAV` player that:

1. opens a `16-bit PCM` file from SD
2. validates sample rate and channel count
3. streams it through the same known-good `ES8311 + I2S1` playback path
