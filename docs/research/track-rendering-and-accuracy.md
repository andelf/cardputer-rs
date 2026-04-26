# Track Rendering And Position Accuracy Notes

## Scope

This note collects the current conclusions from tasks `#12`, `#13`,
`#14`, and `#17` around three questions:

1. which simplification algorithm works best on the Cardputer-Adv
   `204×68` track viewport
2. which metadata is required to separate GNSS noise from rendering loss
3. how the current board firmware visualizes motion

This is the working integration note for task `#16`.

Related files:

- [src/gps.rs](/Users/mono/Elec/ESP/cardputer-rs/src/gps.rs:1)
- [src/bin/gps_sd_jsonl_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/gps_sd_jsonl_demo.rs:1)
- [docs/research/track-params-chosen.md](/Users/mono/Elec/ESP/cardputer-rs/docs/research/track-params-chosen.md:1)
- [scripts/gps_track_lab.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/gps_track_lab.py:1)
- [scripts/gps_track_sweep.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/gps_track_sweep.py:1)
- [scripts/render_track_report.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/render_track_report.py:1)

## Dataset

Current desktop evaluation uses the exported SD logs under
[`tmp/httpd-export/`](/Users/mono/Elec/ESP/cardputer-rs/tmp/httpd-export:1):

- `GPS0004.JSL`
- `GPS0005.JSL`

`GPS0005.JSL` is the main comparison sample because it carries the
richest stable fix segment. `GPS0004.JSL` is the cross-check sample used
to avoid overfitting to a single walk.

## Board State

Current board firmware in
[src/bin/gps_sd_jsonl_demo.rs](/Users/mono/Elec/ESP/cardputer-rs/src/bin/gps_sd_jsonl_demo.rs:1)
contains these choices:

- simplification: screen-space near-point merge + VW
- target point count: `100`
- merge distance: `1px`
- track coloring: speed-banded polyline
- current point highlight: white

## What Was Added In #12

The logger now persists quality metadata required for later filtering:

- `fix_quality`
- `fix_type`
- `hdop`

Those fields now flow through:

- `GpsSnapshot`
- status screen text
- JSONL line writer in `gps_sd_jsonl_demo`

This gives the next round a clean way to compare:

- raw GNSS quality
- simplification loss
- quality-filtered rendering

## Simplification Decision

The detailed sweep and parameter justification live in
[track-params-chosen.md](/Users/mono/Elec/ESP/cardputer-rs/docs/research/track-params-chosen.md:1).

Current default:

```rust
const TRACK_TARGET_POINTS: usize = 100;
const TRACK_SCREEN_MERGE_DISTANCE_PX: i32 = 1;
```

Reason:

- `VW 100` improves `GPS0005` worst-case deviation from `1.486px` to
  `0.923px`
- point count stays fixed and embedded-safe
- visual density stays high enough for a live-growing track
- the change is one constant and already passed on-device flash

## Desktop Comparison Snapshot

The latest rendered report for `GPS0005.JSL` is under
[`tmp/track-report/`](/Users/mono/Elec/ESP/cardputer-rs/tmp/track-report:1).

Key numbers:

| panel | points | max deviation |
|---|---:|---:|
| Raw Full | 1441 | 0.000 px |
| Legacy Board | 132 | 0.784 px |
| RDP Screen | 21 | 1.342 px |
| VW Screen (Current) | 80 | 1.486 px |
| Hybrid Screen | 53 | 1.617 px |

After task `#14`, the board firmware moved from `VW 80` to `VW 100`.
That improvement is already reflected in the parameter sweep note and in
the board binary, while the static comparison report still serves as the
baseline reference for the earlier variants.

## Speed Visualization

Task `#17` adds a speed-colored track view.

Current implementation:

- each `TrackPoint` stores `speed_kmh_tenths`
- speed strings from `GpsSnapshot.speed` are parsed from either `kn` or
  `kmh`
- each line segment uses the end-point speed bucket color
- a compact bottom legend is rendered as `S / W / R / F`

Current bucket mapping:

| label | range |
|---|---|
| `S` | `0.0 – 2.0 km/h` |
| `W` | `2.1 – 6.0 km/h` |
| `R` | `6.1 – 15.0 km/h` |
| `F` | `15.1+ km/h` |

This first version optimizes for immediate readability. The next tuning
pass can refine:

- exact thresholds
- legend placement
- color palette contrast

## Position Accuracy Model

Current exported logs before `#12` do not contain explicit quality
fields. That means historical `GPS0004/GPS0005` comparisons blend two
error sources:

- GNSS measurement noise
- simplification / rendering loss

With `fix_quality / fix_type / hdop` now in the pipeline, the next round
can separate those two contributions.

Immediate practical interpretation:

- past reports quantify rendering loss on top of real field data
- future reports can quantify quality-filtered rendering loss
- quality-aware filtering belongs in task `#15`

## Quality Filtering Result

Task `#15` adds the first real answer for quality-gated rendering.

Current conclusion:

- do not add a hard `sats` gate in `TrackState::push()`
- keep all points for simplification
- prefer quality visualization or quality-weighted simplification over
  pre-delete filtering

Why:

The current old logs do not carry `hdop`, so the first pass used
`sats_min` as a weak proxy for quality. On both `GPS0004` and `GPS0005`,
hard filtering before `VW-100` made the final track worse.

`GPS0005` example:

| gate | kept | dropped | max_dev | mean_dev |
|---|---:|---:|---:|---:|
| no filter | 1441 | 0 | 0.92 px | 0.056 px |
| `sats >= 15` | 1125 | 316 | 2.00 px | 0.129 px |
| `sats >= 18` | 828 | 613 | 2.83 px | 0.295 px |
| `sats >= 20` | 507 | 934 | 6.18 px | 0.789 px |

Interpretation:

- the point cloud contains both noise and geometric support
- VW already removes many low-value jitter points
- a hard pre-filter deletes intermediate points that help preserve
  curvature
- after those points disappear, VW connects wider straight segments and
  the rendered path drifts away more

This means the best current policy is:

1. keep the live input stream intact
2. use quality metadata for analysis and visualization
3. evaluate quality-aware weighting later

## Recommended Follow-Up

Two quality-aware directions remain attractive:

1. UI-level quality marking
   - keep every point
   - color poor-quality segments differently
   - preserve path continuity while exposing trust level
2. weighted VW
   - keep every point in the candidate set
   - bias eviction toward high-`hdop` or low-quality fixes
   - preserve structural points better than hard deletion

The current recommendation favors UI-level quality marking first because
it is simpler, reversible, and keeps all trajectory information visible.

## Re-running Quality Analysis

Current tools:

- [scripts/gps_track_filter.py](/Users/mono/Elec/ESP/cardputer-rs/scripts/gps_track_filter.py:1)
- [docs/research/track-quality-filter.md](/Users/mono/Elec/ESP/cardputer-rs/docs/research/track-quality-filter.md:1)

Old logs can be checked with `sats` gates. New logs produced after task
`#12` can use real quality constraints:

```bash
python3 scripts/gps_track_filter.py --samples GPS0006.JSL --hdop-max 2.0 --fix-type-min 3
```

That next run will show whether true `hdop` filtering behaves better
than the `sats` proxy on the current field dataset.
