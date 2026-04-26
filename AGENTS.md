# Project Agent Notes

## Local Reference Paths

These local paths have already been verified on this machine and are safe to use as the primary reference set for this project.

### Board Documentation

- Board summary and pin map:
  `<local-board-docs>/m5stack-cardputer-adv.md`

### Official Cardputer Sources

- Arduino library:
  `<local-reference>/M5Cardputer`
- Factory firmware / ESP-IDF reference:
  `<local-reference>/M5Cardputer-UserDemo`

### Audio / Codec References

- Local ES8311 header reference:
  `<local-reference>/es8311.h`
- Local ES8311 register map reference:
  `<local-reference>/es8311_reg.h`
- M5Unified source used to confirm Cardputer-Adv speaker init:
  `<local-reference>/M5Unified/src/M5Unified.cpp`

### Project-Adjacent Reference Code

- Local driver pattern reference repository:
  `<local-reference>/EDRV`
- Earlier Cardputer hardware research notes:
  `<local-reference>/agent-research/2026-02-05-m5stack-cardputer-hardware`

## Current Working Conventions

- Prefer local verified references before pulling new upstream code.
- For refactors, preserve runtime logic equivalence first and move structure second.
- Keep the working implementation chain intact during refactors. For this project that means board bring-up and peripheral drivers should stay on the already-validated libraries and call paths until equivalence is proven on hardware.
- Do not swap display, audio, or SD middleware during a structural refactor. Library changes require their own bring-up step and their own validation pass.
- For display bring-up, keep `ColorInversion::Inverted` enabled on this panel.
- For display refactors, keep using the last hardware-validated initialization path. Do not replace a working `SPIInterface + ExclusiveDevice + mipidsi08` chain with a new custom interface inside a cleanup-only change.
- For ES8311 audio work, treat microphone and speaker as time-sliced paths and switch the codec mode explicitly.
- For SD recording flows, prefer sequence state in `RECSEQ.TXT`.
- For geometry-heavy UI layout tuning, use:
  `scripts/layout_solver.py`
