# Audio Key Recording Notes

## Scope

This note records the bring-up issues around the key-triggered WAV recording demo:

- [src/bin/audio_record_wav_key.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav_key.rs:1)

The stable reference path remains:

- [src/bin/audio_record_wav.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav.rs:1)

That file is the known-good auto-record variant and should stay untouched while new recording flows are explored.

## Observable Failures

The broken versions had three distinct symptoms:

1. First recording worked, second recording showed a flat waveform
2. Second recording saved a zero-byte payload
3. In some intermediate versions, recording could start and then appear frozen

Typical serial output from the broken second recording looked like:

```text
INFO - recording started: REC0034.WAV
INFO - recording stopping at 0 samples
INFO - saved 0 mono samples to REC0034.WAV (0 bytes payload, 44 bytes total, ...)
```

That pattern means the UI state changed, the stop path executed, and no audio samples were captured in the second session.

## Root Cause

The core issue was `I2S RX DMA` session reuse.

An early key-triggered implementation created one long-lived `read_dma_circular()` transfer and reused it across multiple record sessions. That looked convenient, but it left the receive path in a bad state after the first session completed and the code spent time saving to SD.

The practical effect was:

- first session could work
- second session could enter the recording UI
- `samples_written` stayed at `0`
- save completed with only the `44-byte` WAV header

This was the real failure. Key handling noise created confusion in some intermediate tests, but the stable second-session failure came from reusing the DMA receive transfer.

## What Did Not Work Reliably

These patterns were unstable:

- keeping one circular RX transfer alive across idle, record, save, and next record
- trying to "flush until empty" with a loop around `available()` and `pop()` on an active circular DMA stream
- mixing record session state and transport state into one always-running loop

The "flush until empty" idea is especially misleading for circular DMA. Data keeps arriving, so "empty" is not a stable target.

## Stable Fix

The working fix is simple:

1. Build `I2S RX`
2. When a new recording starts, create a fresh `read_dma_circular()` transfer
3. Record samples into RAM
4. Stop recording
5. Drop the transfer
6. Save the RAM buffer to SD
7. Start the next recording with a brand-new transfer

This treats each recording as its own RX DMA session.

That is the key design rule for this board and this current `esp-hal` recording path.

## Practical Rule

For Cardputer audio capture with `esp-hal`:

- keep the codec and peripheral wiring alive
- treat each record action as a fresh DMA receive session
- keep the known-good auto-record demo intact
- explore interaction changes in a separate `src/bin/*` example

## Simplification Direction

The current working fix can still be cleaned up structurally.

The best next refactor is to move one recording session into a helper such as:

```rust
async fn record_once(...) -> usize
```

That helper should:

- create the circular RX transfer
- capture until stop or max duration
- drop the transfer on exit
- return the captured sample count

This keeps the state machine small and preserves the current working behavior.
