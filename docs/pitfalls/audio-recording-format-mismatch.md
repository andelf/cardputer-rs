# Audio Recording Format Mismatch

## Scope

This note records the format-mismatch issue found in the recording demos:

- [src/bin/audio_record_wav.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav.rs:1)
- [src/bin/audio_record_wav_key.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav_key.rs:1)
- [src/bin/audio_record_wav_stream.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/audio_record_wav_stream.rs:1)

The affected symptom was easiest to hear from the streamed WAV recorder, but the root cause sat in the shared microphone capture assumptions.

## Observable Failure

The broken recordings had a valid WAV container:

- `PCM`
- `mono`
- `16-bit`
- `16 kHz`

The payload still sounded heavily distorted:

- speech was muffled
- consonants were hard to recognize
- the waveform looked stair-stepped

Offline inspection of a recorded file showed the key pattern:

- sample values updated only once every `4` samples
- neighboring samples were often exact repeats
- effective bandwidth looked much closer to `4 kHz` capture than true `16 kHz`

That means the file header looked healthy while the PCM stream itself was format-misaligned.

## Root Cause

Two assumptions were out of alignment.

### 1. Codec microphone init drifted away from the board reference

Our local `ES8311` microphone init used a custom clock sequence and custom analog gain path.

The verified Cardputer-Adv reference uses a much smaller register set:

- `0x01 = 0xBA`
- `0x02 = 0x18`
- `0x0D = 0x01`
- `0x0E = 0x02`
- `0x14 = 0x10`
- `0x17 = 0xBF`
- `0x1C = 0x6A`

Our previous init wrote a different clock setup and different mic gain values. That created risk on both the clock side and the ADC output side.

### 2. DMA samples were decoded with the wrong mono reduction rule

The recording demos read DMA data as stereo `i16` pairs and reduced them to mono by picking the larger absolute sample.

That rule is convenient for a waveform demo, but it is a poor default for a codec capture path.

The verified `M5Unified` microphone path averages stereo down to mono after clocking, oversampling, and offset handling. Using peak-pick instead of averaging exaggerates channel mismatch and makes format issues sound worse.

## What Misled The Investigation

These facts made the bug harder to spot:

- the WAV header was internally consistent
- playback duration sounded normal
- there was no obvious full-scale clipping
- DC offset was near zero

That combination points away from a container bug and toward a capture-format bug.

## Practical Fix

The first stabilization step is:

1. Align `ES8311` microphone init with the verified Cardputer-Adv register sequence
2. Reduce stereo capture to mono by averaging channels
3. Keep the rest of the working `I2S RX DMA` path unchanged until new hardware validation confirms a better format choice

## Practical Rule

For Cardputer-Adv microphone work in this repo:

- keep the codec register sequence aligned with the hardware-validated reference
- treat `WAV header is valid` and `PCM payload is valid` as two separate checks
- avoid ad-hoc mono reduction rules in recorder examples
- change capture format in one place and share that logic across all recorder demos
