# Track Simplification Parameters — Default Chosen

## Scope

Pick a default track simplification configuration for the Cardputer-Adv
`gps_sd_jsonl_demo` 204×68 viewport. This note records the sweep setup,
findings, and the recommended default + backup.

Related:

- [scripts/gps_track_sweep.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/gps_track_sweep.py:1)
- [scripts/render_track_report.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/render_track_report.py:1)
- [src/bin/gps_sd_jsonl_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/gps_sd_jsonl_demo.rs:64)
- [task #13](/Users/mono/Elec/ESP/cardputer-rs/docs/research/track-params-chosen.md:1)

## Sweep Setup

| axis | values |
|---|---|
| algorithm | `legacy` (pre-VW board), `vw`, `rdp`, `hybrid` |
| VW targets | 40, 60, 80, 100, 120 |
| RDP epsilons (px) | 0.8, 1.0, 1.2, 1.5, 2.0, 2.5 |
| Hybrid targets × pix_tol × turn_tol | {60, 80, 100} × {1.0, 1.5, 2.0} × {0.8, 1.2, 1.6} |
| samples | `GPS0004.JSL` (1017 fix pts), `GPS0005.JSL` (1441 fix pts) |
| metric | `max_dev_px`, `mean_dev_px`, `simp_points`, in viewport pixel space |
| projection | `lon × cos(mean_lat)` then mapped to 204×68 frame with 2px padding |

## Raw Sweep Data

- CSV: `tmp/track-sweep/sweep.csv`
- Per-sample Pareto SVGs: `tmp/track-sweep/GPS0004-sweep.svg`, `tmp/track-sweep/GPS0005-sweep.svg`
- Pareto candidates under `max_dev ≤ 2.0px` on both samples: `tmp/track-sweep/decision.json`

## Observations

### 1. VW is not monotone in target

On `GPS0005.JSL`:

| VW target | simp_points | max_dev_px | mean_dev_px |
|---|---|---|---|
| 40 | 40 | 1.193 | 0.274 |
| 60 | 60 | 1.486 | 0.141 |
| 80 | 80 | 1.486 | 0.117 |
| 100 | 100 | 0.923 | 0.056 |
| 120 | 120 | 1.000 | 0.034 |

VW's greedy per-step eviction is not globally optimal: a specific
corner stays absorbed until the target crosses ~100 pts, at which point
the worst-case deviation drops sharply. This is a classic VW limitation.

The sharp improvement at 80 → 100 is the most visible lever in the sweep.

### 2. Legacy (pre-VW board) is a strong visual baseline

| sample | pts | max_dev | mean_dev |
|---|---|---|---|
| GPS0004 | 128 | 0.894 | 0.070 |
| GPS0005 | 132 | 0.784 | 0.081 |

The legacy near-point merge + collinear replace preserves real curvature
very well. Its downside is unpredictable steady-state point count:
on long straight highway segments the collinear filter wins and keeps
the count low, but on dense city walking tracks it could creep close to
the 1024 ceiling.

### 3. RDP wins on metric, loses on visual density

RDP dominates the Pareto front when ranked by
`(simp_points, max_dev)` — e.g. `ε=1.0px` → 22.5 avg points / 0.98 px worst.

But a 12–22 point polyline on a 1441-point raw track looks *visibly*
chunky on a 204×68 viewport (segments vs. smooth curve). This matches
the earlier eye-test where RDP lost mid-segment detail even with low
`max_dev`. Good for tile-map servers, not for a live growing board track.

### 4. Hybrid needs `pixel_tol = 1.0` to remain stable

At `pixel_tol ≥ 1.5` the pixel-space collinear replace flattens real
curvature and max_dev jumps to 4–10 px. Only `pixel_tol=1.0` is safe.
Hybrid at `pix=1.0, turn=1.6` lands at ~50 pts with max_dev ≤ 1.77 px on
both samples — reasonable, but VW target=100 is strictly tighter on
max_dev at only 2× the point count.

## Recommendation

### Primary default: VW target = 100

Concrete change in
[src/bin/gps_sd_jsonl_demo.rs:66](/Users/mono/Elec/ESP/cardputer-rs/src/bin/gps_sd_jsonl_demo.rs:66):

```rust
const TRACK_TARGET_POINTS: usize = 100; // was 80
```

Other knobs stay:

```rust
const TRACK_MAX_POINTS: usize = 1024;
const TRACK_SCREEN_MERGE_DISTANCE_PX: i32 = 1;
```

Why:

- **visual**: both samples show max_dev ≤ 0.97 px and mean_dev ≤ 0.06 px.
  On GPS0005 the max_dev drops from `1.486` to `0.923` (37% tighter).
- **RAM**: 100 × `sizeof(TrackPoint)` = 800 B active, fits comfortably in
  the existing 1024-cap buffer. No allocation change.
- **draw cost**: polyline count goes 80 → 100. At 1 Hz GPS updates the
  full redraw is tiny compared to the status text block.
- **minimal change**: one constant, no algorithm change, no RAM regression.

### Backup: VW target = 120

If after speed-color UI (task #17) the viewport needs denser curves,
target=120 still fits RAM and pulls mean_dev below 0.04 px. Max_dev is
slightly worse than 100 on GPS0004 (again VW non-monotonicity) but both
under the 2 px budget.

### Not chosen

- **RDP**: high metric efficiency, poor visual density on live growing track.
- **Hybrid**: only safe at `pix=1.0`, and then dominated by VW-100 on accuracy.
- **Legacy (pre-VW)**: best visual quality when the sample is friendly, but
  the unbounded point count is a hard risk on embedded fixed-RAM systems.

## Integration Hand-off to #14

Cindy when re-integrating:

1. Change `TRACK_TARGET_POINTS` to `100`
2. Keep `TRACK_SCREEN_MERGE_DISTANCE_PX = 1`
3. Leave the current VW loop intact — no algorithm change
4. After flash, eye-check on an on-device walk to confirm no visible
   point-count growth pressure during long runs
5. If fields from task #12 land first (HDOP / fix_quality), optionally
   extend `TrackPoint` to hold hdop_x10 for later use in #15 without
   another schema change

## Re-running

```bash
python3 scripts/gps_track_sweep.py
# or sweep new samples
python3 scripts/gps_track_sweep.py --samples GPS0005.JSL GPS0004.JSL GPSLOG.JSL
```

Output lands in `tmp/track-sweep/`.
