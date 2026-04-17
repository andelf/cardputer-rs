# Backlog

## Audio WAV playback distortion

- Status: open
- Priority: high

Current symptom:
- WAV files from the recorder can be parsed and played.
- Playback duration and speech speed sound normal.
- Voice timbre is heavily distorted.
- The result sounds muffled or format-mismatched.
- Spoken words are hard to recognize.

Facts already confirmed:
- `REC0052.WAV` has a valid WAV container.
- Header fields are correct: `PCM`, `mono`, `16 kHz`, `16-bit`.
- File size and `data_bytes` are internally consistent.
- The current player uses the stable `48 kHz` speaker path.
- `16 kHz` WAV input is expanded to `48 kHz` in software by sample repetition.

Current hypothesis:
- The distortion is in the playback path rather than the file container.
- The most likely areas are sample expansion, mono-to-stereo packing, I2S slot layout, or codec playback configuration.

Next investigation steps:
1. Inspect PCM samples from the middle and tail of recorded files, not only the file start.
2. Compare recorded PCM against what the playback path writes into the DMA buffer.
3. Verify mono/stereo packing and byte order on the TX path.
4. Try a known-good synthetic `16 kHz` speech-like PCM sample through the same playback path.
5. Try a `16 kHz` direct playback path with verified codec settings and compare against the `48 kHz` expanded path.
