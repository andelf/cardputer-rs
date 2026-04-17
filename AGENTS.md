# Project Agent Notes

## Local Reference Paths

These local paths have already been verified on this machine and are safe to use as the primary reference set for this project.

### Board Documentation

- Board summary and pin map:
  `/Users/mono/Elec/boards/m5stack-cardputer-adv.md`

### Official Cardputer Sources

- Arduino library:
  `/tmp/M5Cardputer`
- Factory firmware / ESP-IDF reference:
  `/tmp/M5Cardputer-UserDemo`

### Audio / Codec References

- Local ES8311 header reference:
  `/tmp/es8311.h`
- Local ES8311 register map reference:
  `/tmp/es8311_reg.h`
- M5Unified source used to confirm Cardputer-Adv speaker init:
  `/tmp/M5Unified/src/M5Unified.cpp`

### Project-Adjacent Reference Code

- Local driver pattern reference repository:
  `/Users/mono/Elec/EDRV`
- Earlier Cardputer hardware research notes:
  `/Users/mono/Repos/agent-research/2026-02-05-m5stack-cardputer-hardware`

## Current Working Conventions

- Prefer local verified references before pulling new upstream code.
- For display bring-up, keep `ColorInversion::Inverted` enabled on this panel.
- For ES8311 audio work, treat microphone and speaker as time-sliced paths and switch the codec mode explicitly.
- For SD recording flows, prefer sequence state in `RECSEQ.TXT`.
- For geometry-heavy UI layout tuning, use:
  `scripts/layout_solver.py`
