# Track Quality Gating — Findings and Recommendation

## Scope

Evaluate whether filtering low-quality GNSS fixes (by satellite count,
HDOP, fix type, fix quality) before feeding `TrackState::push()`
improves the rendered track.

Task: #15. Depends on the quality fields added by #12.

## Setup

- Tool: [scripts/gps_track_filter.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/gps_track_filter.py:1)
- Samples: `GPS0004.JSL` (1017 fixes), `GPS0005.JSL` (1441 fixes)
- Simplifier: VW target = 100 (the new default from #13)
- Metric: `max_dev_px`, `mean_dev_px` against the *unfiltered* raw track

The existing JSONL samples predate task #12, so they carry `sats` but
no `hdop / fix_type / fix_quality`. The tool accepts all four fields
and falls back to `sats` when the others are absent. When a fresh
capture with real HDOP fields arrives, the same command reproduces the
full filter comparison.

## Results (sats proxy, VW-100)

### GPS0004.JSL (raw=1017, no real HDOP)

| gate | kept | dropped | simp pts | max_dev | mean_dev |
|---|---|---|---|---|---|
| none | 1017 | 0 | 100 | **0.822px** | **0.023px** |
| sats ≥ 12 | 912 | 105 | 100 | 2.000px | 0.080px |
| sats ≥ 15 | 891 | 126 | 100 | 2.000px | 0.080px |
| sats ≥ 18 | 855 | 162 | 100 | 2.000px | 0.084px |
| sats ≥ 20 | 740 | 277 | 100 | 4.243px | 0.180px |

### GPS0005.JSL (raw=1441, no real HDOP)

| gate | kept | dropped | simp pts | max_dev | mean_dev |
|---|---|---|---|---|---|
| none | 1441 | 0 | 100 | **0.923px** | **0.056px** |
| sats ≥ 12 | 1420 | 21 | 100 | 0.923px | 0.056px |
| sats ≥ 15 | 1125 | 316 | 100 | 2.000px | 0.129px |
| sats ≥ 18 | 828 | 613 | 100 | 2.828px | 0.295px |
| sats ≥ 20 | 507 | 934 | 100 | 6.177px | 0.789px |

## Finding — sats-based hard filter hurts

The filter is **not free**. On both samples every non-trivial sats
threshold **increases** the visual deviation of the final drawn track
against the unfiltered reality, in several cases dramatically:

- GPS0005 + `sats ≥ 18`: drops 42.5% of samples, `max_dev` 0.92 → 2.83 px (3×)
- GPS0005 + `sats ≥ 20`: drops 65% of samples, `max_dev` 0.92 → 6.18 px (7×)

Why: VW already handles low-quality jitter by evicting low-area points
(which tend to be co-linear or near-duplicates). Removing *input* points
before VW runs creates gaps in the polyline; VW then draws long straight
edges across what was a gentle curve, and the straight edge deviates
from the true path more than the jittery points it replaced.

In other words — **noise the user sees on the board is smoothing the
polyline as much as it is adding jitter**, and VW uses it.

## Caveats before acting

1. `sats` is a weak proxy. HDOP is the direct GNSS quality metric. HDOP
   filtering may behave differently (often a single bad fix has *all*
   markers — low sats, high HDOP, 2D fix — and dropping it is safe).

2. These samples are from one device, one day, one part of Beijing.
   Multi-path in urban canyons can produce a "bad-sats" spike that
   looks nothing like the typical noise profile.

3. The raw tracks here were already smoothed by VW-100. On a higher
   target (e.g. legacy-style 128 pts) the filter might behave differently.

## Recommendation

**Do not add a hard `sats`-based gate to `TrackState::push()`.** It is
counterproductive against VW-100 on the samples we have.

**Hold on HDOP-based gating** until real HDOP data is in a JSONL sample.
The tool is ready: re-run as

```bash
python3 scripts/gps_track_filter.py \
  --samples GPS0006.JSL \
  --hdop-max 2.0 --fix-type-min 3
```

and the same sweep/report pipeline produces a real HDOP comparison.

**Two alternative strategies to consider after #12 JSONL data arrives,
if HDOP gating also hurts:**

1. **Weighted VW**: bias VW eviction to prefer dropping high-HDOP points
   first (keep the low-HDOP structural points at all costs). This adds
   information to the simplifier rather than removing it from the input.

2. **UI-level quality flagging**: keep drawing every point, but color
   segments with hdop > threshold in a different shade (e.g. a faded
   red). The user sees both the path and its reliability. This pairs
   naturally with the speed-color work in #17 — both are per-segment
   channels.

My recommendation is to try strategy (2) first — the diagnostic value
is high, code cost is low, and it does not risk silently removing real
trajectory detail.

## Real HDOP Result (post-#12 captures)

After `#21` exported `GPS0006.JSL` and `GPS0007.JSL` with real `hdop /
fix_type / fix_quality` fields, the same pipeline runs against true HDOP
gating instead of the `sats` proxy. New artifacts under
`tmp/track-filter-real/`.

### GPS0006.JSL (raw=1818, real HDOP)

| gate | kept | dropped | simp pts | max_dev | mean_dev |
|---|---|---|---|---|---|
| none | 1818 | 0 | 100 | 0.707px | 0.043px |
| `hdop ≤ 1.5` | 1552 | 266 | 100 | 0.707px | 0.046px |
| `hdop ≤ 2.0` | 1580 | 238 | 100 | 0.707px | 0.046px |
| `hdop ≤ 3.0` | 1583 | 235 | 100 | 0.707px | 0.046px |
| `hdop ≤ 5.0` | 1591 | 227 | 100 | **0.555px** | 0.039px |
| `hdop ≤ 2.0, fix_type ≥ 3` | 1580 | 238 | 100 | 0.707px | 0.046px |

### GPS0007.JSL (raw=2137, real HDOP)

| gate | kept | dropped | simp pts | max_dev | mean_dev |
|---|---|---|---|---|---|
| none | 2137 | 0 | 100 | 0.659px | 0.050px |
| `hdop ≤ 1.5` | 1786 | 351 | 100 | 0.707px | **0.007px** |
| `hdop ≤ 2.0` | 1798 | 339 | 100 | 0.707px | **0.007px** |
| `hdop ≤ 3.0` | 1805 | 332 | 100 | 0.707px | **0.007px** |
| `hdop ≤ 5.0` | 1813 | 324 | 100 | 0.707px | **0.007px** |
| `hdop ≤ 2.0, fix_type ≥ 3` | 1798 | 339 | 100 | 0.707px | **0.007px** |

### Finding — real HDOP gating is benign, not destructive

In sharp contrast to the `sats` proxy result above:

- `max_dev` does **not** blow up. It hovers at the noise floor (0.55–0.71 px)
  across every threshold tested.
- `mean_dev` is roughly flat or *better* than the unfiltered baseline
  (GPS0007 drops from 0.050 → 0.007 px under any HDOP gate).
- The dropped count is roughly constant across thresholds 1.5 / 2.0 / 3.0,
  i.e. the HDOP distribution on this device is bimodal: good fixes are
  ≤ 2.0 and bad fixes spike to ~25 (search phase). There is little
  middle ground to tune against.

Why HDOP behaves so differently from sats:

- `sats` is a proxy and a low-sats fix can still be geometrically clean.
  Removing it cuts curvature evidence without removing noise.
- HDOP directly measures position dilution. A high-HDOP fix is *actually*
  noisy, so removing it is signal/noise improvement.
- Combined with the bimodal distribution, real HDOP gating mostly drops
  search-phase records that don't carry geometric content anyway.

### Updated Recommendation

`hdop ≤ 2.0 + fix_type ≥ 3` is **safe** to apply on this device's data.
It is, however, **not a clear win** against VW-100 on the current
samples — `max_dev` does not improve and the visible curve is unchanged.

So the original recommendation still stands as the priority order:

1. UI-level quality coloring (visualize, don't delete) — highest value
2. Weighted VW (bias eviction, keep all input)
3. Hard pre-filter — now safe with real HDOP, but still no measurable
   gain on the rendered track. Defer.

If a future device sample shows non-bimodal HDOP behavior or urban-canyon
multipath, re-run the same sweep — the tooling is in place.

## Artifacts

- `tmp/track-filter/filter.csv` — sats-proxy table
- `tmp/track-filter/GPS0004-filter.svg`, `tmp/track-filter/GPS0005-filter.svg` — sats-proxy dropped points
- `tmp/track-filter-real/filter.csv` — real HDOP table on GPS0006/0007
- `tmp/track-filter-real/GPS0006-filter.svg`, `tmp/track-filter-real/GPS0007-filter.svg` — real HDOP dropped points

## Re-running

```bash
# default: sats proxy sweep on GPS0004 + GPS0005
python3 scripts/gps_track_filter.py

# single explicit gate
python3 scripts/gps_track_filter.py --sats-min 18

# real HDOP run (post-#21 captures live in tmp/httpd-export-latest/)
python3 scripts/gps_track_filter.py \
  --export-dir tmp/httpd-export-latest \
  --samples GPS0006.JSL GPS0007.JSL \
  --output-dir tmp/track-filter-real \
  --hdop-max 2.0 --fix-type-min 3
```
