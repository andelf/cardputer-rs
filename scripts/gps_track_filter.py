#!/usr/bin/env python3
"""Evaluate GNSS-quality gating on recorded JSONL samples.

Given one or more JSONL samples and a set of thresholds, this tool:
  * filters raw fix points by sats / hdop / fix_type / fix_quality
  * runs the chosen simplification (default: VW target=100) on filtered
    and unfiltered points
  * reports point-count and deviation metrics side by side
  * renders an SVG with the dropped points highlighted in red

When real HDOP / fix_type fields are present in the JSONL (post task #12)
just pass `--hdop-max` and `--fix-type-min` and the same pipeline
produces real filter results. Without those fields the tool degrades
gracefully and skips HDOP / fix_type gating.

Usage examples:
  python scripts/gps_track_filter.py
  python scripts/gps_track_filter.py --sats-min 18
  python scripts/gps_track_filter.py --hdop-max 2.0 --fix-type-min 3
  python scripts/gps_track_filter.py --samples GPS0005.JSL --sweep-sats 12 15 18 20
"""
from __future__ import annotations

import argparse
import csv
import html
import json
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from render_track_report import (  # noqa: E402
    HEIGHT,
    WIDTH,
    load_points_with_quality,
    map_point,
    max_deviation,
    mean_lat_cos,
    projected_bounds,
    vw,
)

EXPORT_DIR = ROOT / "tmp" / "httpd-export"
DEFAULT_OUTPUT_DIR = ROOT / "tmp" / "track-filter"
DEFAULT_SAMPLES = ["GPS0004.JSL", "GPS0005.JSL"]
DEFAULT_VW_TARGET = 100


@dataclass
class Gate:
    sats_min: int | None = None
    hdop_max: float | None = None
    fix_type_min: int | None = None
    fix_quality_min: int | None = None

    def allow(self, record: dict) -> bool:
        if self.sats_min is not None:
            sats = record.get("sats")
            if sats is None or sats < self.sats_min:
                return False
        if self.hdop_max is not None:
            hdop = record.get("hdop")
            if hdop is None or hdop > self.hdop_max:
                return False
        if self.fix_type_min is not None:
            ft = record.get("fix_type")
            if ft is None or not _parse_fix_type_rank(ft) >= self.fix_type_min:
                return False
        if self.fix_quality_min is not None:
            fq = record.get("fix_quality")
            if fq is None or not _parse_fix_quality_rank(fq) >= self.fix_quality_min:
                return False
        return True

    def describe(self) -> str:
        parts = []
        if self.sats_min is not None:
            parts.append(f"sats>={self.sats_min}")
        if self.hdop_max is not None:
            parts.append(f"hdop<={self.hdop_max}")
        if self.fix_type_min is not None:
            parts.append(f"fix_type>={self.fix_type_min}")
        if self.fix_quality_min is not None:
            parts.append(f"fix_quality>={self.fix_quality_min}")
        return ",".join(parts) if parts else "none"


def _parse_fix_type_rank(fix_type: str) -> int:
    if fix_type is None:
        return 0
    text = str(fix_type).strip().upper()
    if text in {"3D", "FIX_3D", "3"}:
        return 3
    if text in {"2D", "FIX_2D", "2"}:
        return 2
    if text in {"NO FIX", "1"}:
        return 1
    try:
        return int(text)
    except ValueError:
        return 0


def _parse_fix_quality_rank(fix_quality: str) -> int:
    if fix_quality is None:
        return 0
    try:
        return int(str(fix_quality).strip())
    except ValueError:
        mapping = {
            "INVALID": 0,
            "GPS": 1,
            "DGPS": 2,
            "RTK FIXED": 4,
            "RTK FLOAT": 5,
        }
        return mapping.get(str(fix_quality).strip().upper(), 0)


@dataclass
class FilterRow:
    sample: str
    gate: str
    raw_points: int
    filtered_points: int
    dropped: int
    simp_points: int
    max_dev_px: float
    mean_dev_px: float


def _record_to_coords(records: list[dict]) -> list[tuple[int, int]]:
    return [(r["lat_e7"], r["lon_e7"]) for r in records]


def _mean_dev(raw_screen, simp_screen) -> float:
    from render_track_report import perpendicular_distance
    if len(raw_screen) <= 1 or len(simp_screen) <= 1:
        return 0.0
    total = 0.0
    for p in raw_screen:
        best = min(
            perpendicular_distance(p, simp_screen[i], simp_screen[i + 1])
            for i in range(len(simp_screen) - 1)
        )
        total += best
    return total / len(raw_screen)


def evaluate(
    sample: str,
    records: list[dict],
    meta: dict,
    gate: Gate,
    vw_target: int,
) -> tuple[FilterRow, list[dict], list[tuple[int, int]]]:
    kept = [r for r in records if gate.allow(r)]
    dropped = len(records) - len(kept)

    raw_coords = _record_to_coords(records)
    kept_coords = _record_to_coords(kept)
    if not kept_coords:
        return FilterRow(
            sample=sample,
            gate=gate.describe(),
            raw_points=len(records),
            filtered_points=0,
            dropped=dropped,
            simp_points=0,
            max_dev_px=0.0,
            mean_dev_px=0.0,
        ), [], []

    lon_scale = mean_lat_cos(raw_coords)
    bounds = projected_bounds(raw_coords)
    raw_screen = [map_point(p, bounds, lon_scale) for p in raw_coords]
    kept_screen = [map_point(p, bounds, lon_scale) for p in kept_coords]
    simp_screen = vw(kept_screen, vw_target)
    return FilterRow(
        sample=sample,
        gate=gate.describe(),
        raw_points=len(records),
        filtered_points=len(kept),
        dropped=dropped,
        simp_points=len(simp_screen),
        max_dev_px=max_deviation(raw_screen, simp_screen),
        mean_dev_px=_mean_dev(raw_screen, simp_screen),
    ), kept, simp_screen


def render_svg(
    sample: str,
    records: list[dict],
    results: list[tuple[Gate, FilterRow, list[dict], list[tuple[int, int]]]],
    output_path: Path,
) -> None:
    scale = 2.4
    panel_w = 580
    panel_h = 330
    cols = 2
    row_gap = 32
    top_pad = 150

    raw_coords = _record_to_coords(records)
    lon_scale = mean_lat_cos(raw_coords)
    bounds = projected_bounds(raw_coords)
    raw_screen = [map_point(p, bounds, lon_scale) for p in raw_coords]

    rows = (len(results) + cols - 1) // cols
    total_h = top_pad + rows * (panel_h + row_gap) + 60
    total_w = 40 + cols * panel_w + (cols - 1) * 40 + 40

    def panel_svg(x0: int, y0: int, gate: Gate, row: FilterRow, kept: list[dict], simp_screen: list[tuple[int, int]]) -> str:
        inner_x = x0 + 24
        inner_y = y0 + 88
        kept_set = {(r["lat_e7"], r["lon_e7"]) for r in kept}
        dropped_records = [r for r in records if (r["lat_e7"], r["lon_e7"]) not in kept_set]
        dropped_screen = [map_point((r["lat_e7"], r["lon_e7"]), bounds, lon_scale) for r in dropped_records]
        raw_line = " ".join(f"{inner_x + x * scale},{inner_y + y * scale}" for x, y in raw_screen)
        simp_line = " ".join(f"{inner_x + x * scale},{inner_y + y * scale}" for x, y in simp_screen)
        drops_svg = "\n".join(
            f'<circle cx="{inner_x + x * scale}" cy="{inner_y + y * scale}" r="2.5" fill="#ff6a5c" fill-opacity="0.7"/>'
            for x, y in dropped_screen
        )
        return f"""
    <g>
      <rect x="{x0}" y="{y0}" width="{panel_w}" height="{panel_h}" rx="18" fill="#132028" stroke="#2f4652"/>
      <text x="{x0 + 20}" y="{y0 + 30}" fill="#dcecf1" font-size="18" font-family="Menlo, monospace">{html.escape(gate.describe() or 'no filter')}</text>
      <text x="{x0 + 20}" y="{y0 + 54}" fill="#89a5af" font-size="12" font-family="Menlo, monospace">raw {row.raw_points} → kept {row.filtered_points} (dropped {row.dropped})</text>
      <text x="{x0 + 20}" y="{y0 + 72}" fill="#89a5af" font-size="12" font-family="Menlo, monospace">VW({row.simp_points}) max_dev {row.max_dev_px:.2f}px · mean {row.mean_dev_px:.2f}px</text>
      <rect x="{inner_x}" y="{inner_y}" width="{WIDTH * scale}" height="{HEIGHT * scale}" rx="12" fill="#102029" stroke="#2f4652"/>
      <polyline points="{raw_line}" fill="none" stroke="#7b9098" stroke-opacity="0.22" stroke-width="1.2"/>
      <polyline points="{simp_line}" fill="none" stroke="#4cd08a" stroke-width="3"/>
      {drops_svg}
    </g>"""

    panels = []
    for idx, (gate, row, kept, simp_screen) in enumerate(results):
        col = idx % cols
        rrow = idx // cols
        x0 = 40 + col * (panel_w + 40)
        y0 = top_pad + rrow * (panel_h + row_gap)
        panels.append(panel_svg(x0, y0, gate, row, kept, simp_screen))

    svg = (
        f"""<svg xmlns="http://www.w3.org/2000/svg" width="{total_w}" height="{total_h}" viewBox="0 0 {total_w} {total_h}">"""
        f"""<rect width="{total_w}" height="{total_h}" fill="#0d1418"/>"""
        f"""<text x="40" y="48" fill="#dcecf1" font-size="28" font-family="Menlo, monospace">Track Quality Filter · {html.escape(sample)}</text>"""
        f"""<text x="40" y="78" fill="#89a5af" font-size="14" font-family="Menlo, monospace">raw points = {len(records)} · VW target = {DEFAULT_VW_TARGET} · viewport 204x68</text>"""
        f"""<text x="40" y="104" fill="#89a5af" font-size="14" font-family="Menlo, monospace">dropped fixes marked red · green polyline is simplified track of kept points</text>"""
        + "\n".join(panels)
        + """</svg>"""
    )
    output_path.write_text(svg)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--samples", nargs="*", default=DEFAULT_SAMPLES)
    parser.add_argument("--export-dir", type=Path, default=EXPORT_DIR,
                        help="directory containing the JSONL samples (default: tmp/httpd-export)")
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT_DIR)
    parser.add_argument("--sats-min", type=int, default=None, help="single sats threshold (overrides --sweep-sats)")
    parser.add_argument("--sweep-sats", nargs="*", type=int, default=[12, 15, 18, 20])
    parser.add_argument("--hdop-max", type=float, default=None)
    parser.add_argument("--fix-type-min", type=int, default=None)
    parser.add_argument("--fix-quality-min", type=int, default=None)
    parser.add_argument("--vw-target", type=int, default=DEFAULT_VW_TARGET)
    args = parser.parse_args()
    args.output_dir.mkdir(parents=True, exist_ok=True)

    all_rows: list[FilterRow] = []
    for sample in args.samples:
        path = args.export_dir / sample
        records, meta = load_points_with_quality(path)
        if not records:
            print(f"skip {sample} (no fixes)")
            continue
        print(f"\n{sample}: raw fixes = {len(records)} hdop={meta['has_hdop']} fix_type={meta['has_fix_type']} fix_quality={meta['has_fix_quality']}")

        gates: list[Gate] = []
        gates.append(Gate())  # baseline, no filter
        if args.hdop_max is not None or args.fix_type_min is not None or args.fix_quality_min is not None or args.sats_min is not None:
            gates.append(Gate(
                sats_min=args.sats_min,
                hdop_max=args.hdop_max,
                fix_type_min=args.fix_type_min,
                fix_quality_min=args.fix_quality_min,
            ))
        else:
            for s in args.sweep_sats:
                gates.append(Gate(sats_min=s))

        results: list[tuple[Gate, FilterRow, list[dict], list[tuple[int, int]]]] = []
        for gate in gates:
            row, kept, simp_screen = evaluate(sample, records, meta, gate, args.vw_target)
            all_rows.append(row)
            results.append((gate, row, kept, simp_screen))
            print(f"  {row.gate:<18} raw {row.raw_points} → kept {row.filtered_points} (−{row.dropped})  VW({row.simp_points}) max_dev {row.max_dev_px:.3f}px mean {row.mean_dev_px:.3f}px")

        render_svg(sample, records, results, args.output_dir / f"{Path(sample).stem}-filter.svg")

    with (args.output_dir / "filter.csv").open("w", newline="") as fh:
        writer = csv.writer(fh)
        writer.writerow(["sample", "gate", "raw_points", "filtered_points", "dropped", "simp_points", "max_dev_px", "mean_dev_px"])
        for row in all_rows:
            writer.writerow([
                row.sample, row.gate, row.raw_points, row.filtered_points, row.dropped,
                row.simp_points, f"{row.max_dev_px:.3f}", f"{row.mean_dev_px:.3f}",
            ])
    print(f"\ncsv: {args.output_dir / 'filter.csv'}")


if __name__ == "__main__":
    main()
