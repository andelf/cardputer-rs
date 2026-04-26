#!/usr/bin/env python3
"""Headless parameter sweep for GPS track simplification on the 204x68 viewport.

Reuses primitives from render_track_report (rdp / vw / hybrid / projection /
max_deviation) and searches across (algorithm, parameters) for each JSONL
sample, producing:

  * CSV of every (sample, config) with points / max_dev / mean_dev
  * JSON summary with the Pareto frontier and a recommended default
  * Optional SVG report per sample covering the top candidates

Run:
  python scripts/gps_track_sweep.py
  python scripts/gps_track_sweep.py --samples GPS0005.JSL GPS0004.JSL
"""
from __future__ import annotations

import argparse
import csv
import html
import json
import math
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from render_track_report import (  # noqa: E402
    HEIGHT,
    WIDTH,
    current_board,
    hybrid,
    load_points,
    map_point,
    max_deviation,
    mean_lat_cos,
    perpendicular_distance,
    projected_bounds,
    rdp,
    vw,
)

EXPORT_DIR = ROOT / "tmp" / "httpd-export"
DEFAULT_OUTPUT_DIR = ROOT / "tmp" / "track-sweep"
DEFAULT_SAMPLES = ["GPS0004.JSL", "GPS0005.JSL"]

VW_TARGETS = [40, 60, 80, 100, 120]
RDP_EPSILONS = [0.8, 1.0, 1.2, 1.5, 2.0, 2.5]
HYBRID_COMBOS = [
    (target, pixel, turn)
    for target in (60, 80, 100)
    for pixel in (1.0, 1.5, 2.0)
    for turn in (0.8, 1.2, 1.6)
]

MAX_DEV_BUDGET_PX = 2.0


@dataclass
class SweepRow:
    sample: str
    raw_points: int
    algo: str
    params: str
    simp_points: int
    max_dev_px: float
    mean_dev_px: float


def mean_deviation(raw_screen: list[tuple[int, int]], simp_screen: list[tuple[int, int]]) -> float:
    if len(raw_screen) <= 1 or len(simp_screen) <= 1:
        return 0.0
    total = 0.0
    for point in raw_screen:
        best = min(
            perpendicular_distance(point, simp_screen[i], simp_screen[i + 1])
            for i in range(len(simp_screen) - 1)
        )
        total += best
    return total / len(raw_screen)


def rdp_target(screen_raw: list[tuple[int, int]], epsilon: float) -> tuple[list[tuple[int, int]], float]:
    result = rdp(screen_raw, epsilon)
    eps = epsilon
    while len(result) > 1024:
        eps += 0.3
        result = rdp(screen_raw, eps)
    return result, eps


def sweep_sample(sample_name: str) -> tuple[list[SweepRow], dict]:
    path = EXPORT_DIR / sample_name
    raw, meta = load_points(path)
    if not raw:
        return [], {"sample": sample_name, "meta": meta, "rows": []}
    lon_scale = mean_lat_cos(raw)
    bounds = projected_bounds(raw)
    raw_screen = [map_point(point, bounds, lon_scale) for point in raw]
    rows: list[SweepRow] = []

    legacy, _ = current_board(raw, 1024)
    legacy_screen = [map_point(point, bounds, lon_scale) for point in legacy]
    rows.append(
        SweepRow(
            sample=sample_name,
            raw_points=len(raw),
            algo="legacy",
            params="board pre-VW",
            simp_points=len(legacy_screen),
            max_dev_px=max_deviation(raw_screen, legacy_screen),
            mean_dev_px=mean_deviation(raw_screen, legacy_screen),
        )
    )

    for target in VW_TARGETS:
        simp_screen = vw(raw_screen, target)
        rows.append(
            SweepRow(
                sample=sample_name,
                raw_points=len(raw),
                algo="vw",
                params=f"target={target}",
                simp_points=len(simp_screen),
                max_dev_px=max_deviation(raw_screen, simp_screen),
                mean_dev_px=mean_deviation(raw_screen, simp_screen),
            )
        )

    for eps in RDP_EPSILONS:
        simp_screen, actual_eps = rdp_target(raw_screen, eps)
        rows.append(
            SweepRow(
                sample=sample_name,
                raw_points=len(raw),
                algo="rdp",
                params=f"epsilon={eps:.1f}px" + (f" (adjusted={actual_eps:.1f})" if actual_eps != eps else ""),
                simp_points=len(simp_screen),
                max_dev_px=max_deviation(raw_screen, simp_screen),
                mean_dev_px=mean_deviation(raw_screen, simp_screen),
            )
        )

    for target, pixel_tol, turn_tol in HYBRID_COMBOS:
        simp_points = hybrid(raw, target, pixel_tol=pixel_tol, turn_tol=turn_tol)
        simp_screen = [map_point(point, bounds, lon_scale) for point in simp_points]
        rows.append(
            SweepRow(
                sample=sample_name,
                raw_points=len(raw),
                algo="hybrid",
                params=f"target={target} pix={pixel_tol} turn={turn_tol}",
                simp_points=len(simp_screen),
                max_dev_px=max_deviation(raw_screen, simp_screen),
                mean_dev_px=mean_deviation(raw_screen, simp_screen),
            )
        )

    summary = {
        "sample": sample_name,
        "meta": meta,
        "rows": [row.__dict__ for row in rows],
    }
    return rows, summary


def pareto(rows: list[SweepRow]) -> list[SweepRow]:
    """Return rows that are not strictly dominated on (points, max_dev)."""
    candidates: list[SweepRow] = []
    for row in rows:
        dominated = False
        for other in rows:
            if other is row:
                continue
            if (
                other.simp_points <= row.simp_points
                and other.max_dev_px <= row.max_dev_px
                and (other.simp_points < row.simp_points or other.max_dev_px < row.max_dev_px)
            ):
                dominated = True
                break
        if not dominated:
            candidates.append(row)
    candidates.sort(key=lambda r: (r.simp_points, r.max_dev_px))
    return candidates


def pick_default(rows_by_sample: dict[str, list[SweepRow]]) -> dict:
    """Rank configs that appear on the Pareto front across all samples.

    Scoring rule:
      * Must satisfy max_dev <= MAX_DEV_BUDGET_PX on every sample
      * Prefer fewer points (board RAM / draw speed)
      * Break ties with lower worst-case max_dev
    """
    config_keys: dict[tuple[str, str], list[SweepRow]] = {}
    for rows in rows_by_sample.values():
        for row in rows:
            config_keys.setdefault((row.algo, row.params), []).append(row)

    ranked = []
    for key, instances in config_keys.items():
        if len(instances) != len(rows_by_sample):
            continue
        worst_dev = max(r.max_dev_px for r in instances)
        avg_points = sum(r.simp_points for r in instances) / len(instances)
        if worst_dev > MAX_DEV_BUDGET_PX:
            continue
        ranked.append(
            {
                "algo": key[0],
                "params": key[1],
                "worst_max_dev_px": round(worst_dev, 3),
                "avg_points": round(avg_points, 1),
                "per_sample": [
                    {
                        "sample": r.sample,
                        "points": r.simp_points,
                        "max_dev_px": round(r.max_dev_px, 3),
                        "mean_dev_px": round(r.mean_dev_px, 3),
                    }
                    for r in instances
                ],
            }
        )
    ranked.sort(key=lambda c: (c["avg_points"], c["worst_max_dev_px"]))
    return {
        "budget_max_dev_px": MAX_DEV_BUDGET_PX,
        "candidates": ranked[:12],
    }


def write_csv(path: Path, rows: list[SweepRow]) -> None:
    with path.open("w", newline="") as fh:
        writer = csv.writer(fh)
        writer.writerow([
            "sample", "raw_points", "algo", "params",
            "simp_points", "max_dev_px", "mean_dev_px",
        ])
        for row in rows:
            writer.writerow([
                row.sample,
                row.raw_points,
                row.algo,
                row.params,
                row.simp_points,
                f"{row.max_dev_px:.3f}",
                f"{row.mean_dev_px:.3f}",
            ])


def render_sample_report(
    sample: str,
    raw: list[tuple[int, int]],
    raw_screen: list[tuple[int, int]],
    bounds: tuple[float, float, float, float],
    lon_scale: float,
    candidates: list[SweepRow],
    output_path: Path,
) -> None:
    """Render an SVG with raw + top candidate panels for one sample."""
    scale = 2.4
    panel_w = 580
    panel_h = 290
    row_gap = 32
    top_pad = 150
    cols = 2
    count = len(candidates)
    rows = (count + cols - 1) // cols
    total_h = top_pad + rows * (panel_h + row_gap) + 60
    total_w = 40 + cols * panel_w + (cols - 1) * 40 + 40

    def panel_svg(x0: int, y0: int, row: SweepRow, simp_screen: list[tuple[int, int]]) -> str:
        inner_x = x0 + 24
        inner_y = y0 + 64
        raw_line = " ".join(f"{inner_x + x * scale},{inner_y + y * scale}" for x, y in raw_screen)
        simp_line = " ".join(f"{inner_x + x * scale},{inner_y + y * scale}" for x, y in simp_screen)
        start_pt = simp_screen[0] if simp_screen else (0, 0)
        end_pt = simp_screen[-1] if simp_screen else (0, 0)
        sx, sy = inner_x + start_pt[0] * scale, inner_y + start_pt[1] * scale
        ex, ey = inner_x + end_pt[0] * scale, inner_y + end_pt[1] * scale
        return f"""
    <g>
      <rect x="{x0}" y="{y0}" width="{panel_w}" height="{panel_h}" rx="18" fill="#132028" stroke="#2f4652"/>
      <text x="{x0 + 20}" y="{y0 + 30}" fill="#dcecf1" font-size="20" font-family="Menlo, monospace">{html.escape(row.algo.upper())} · {row.simp_points} pts</text>
      <text x="{x0 + 20}" y="{y0 + 52}" fill="#89a5af" font-size="12" font-family="Menlo, monospace">{html.escape(row.params)}</text>
      <text x="{x0 + panel_w - 20}" y="{y0 + 30}" text-anchor="end" fill="#89a5af" font-size="12" font-family="Menlo, monospace">max {row.max_dev_px:.2f}px · mean {row.mean_dev_px:.2f}px</text>
      <rect x="{inner_x}" y="{inner_y}" width="{WIDTH * scale}" height="{HEIGHT * scale}" rx="12" fill="#102029" stroke="#2f4652"/>
      <polyline points="{raw_line}" fill="none" stroke="#7b9098" stroke-opacity="0.25" stroke-width="1.3"/>
      <polyline points="{simp_line}" fill="none" stroke="#4cd08a" stroke-width="3"/>
      <circle cx="{sx}" cy="{sy}" r="5" fill="#5fd8ff"/>
      <circle cx="{ex}" cy="{ey}" r="6" fill="#ffd85f"/>
    </g>"""

    panels_svg = []
    for idx, row in enumerate(candidates):
        col = idx % cols
        rrow = idx // cols
        x0 = 40 + col * (panel_w + 40)
        y0 = top_pad + rrow * (panel_h + row_gap)
        if row.algo == "vw":
            target = int(row.params.split("=")[1])
            simp_screen = vw(raw_screen, target)
        elif row.algo == "rdp":
            epsilon = float(row.params.split("=")[1].split("px")[0])
            simp_screen, _ = rdp_target(raw_screen, epsilon)
        elif row.algo == "hybrid":
            parts = dict(kv.split("=") for kv in row.params.split())
            simp_points = hybrid(
                raw,
                int(parts["target"]),
                pixel_tol=float(parts["pix"]),
                turn_tol=float(parts["turn"]),
            )
            simp_screen = [map_point(point, bounds, lon_scale) for point in simp_points]
        elif row.algo == "legacy":
            legacy, _ = current_board(raw, 1024)
            simp_screen = [map_point(point, bounds, lon_scale) for point in legacy]
        else:
            simp_screen = raw_screen
        panels_svg.append(panel_svg(x0, y0, row, simp_screen))

    svg = (
        f"""<svg xmlns="http://www.w3.org/2000/svg" width="{total_w}" height="{total_h}" viewBox="0 0 {total_w} {total_h}">"""
        f"""<rect width="{total_w}" height="{total_h}" fill="#0d1418"/>"""
        f"""<text x="40" y="48" fill="#dcecf1" font-size="28" font-family="Menlo, monospace">Track Sweep · {html.escape(sample)}</text>"""
        f"""<text x="40" y="78" fill="#89a5af" font-size="14" font-family="Menlo, monospace">raw fix points = {len(raw)} · viewport 204x68 · projection lon×cos(mean_lat)</text>"""
        f"""<text x="40" y="104" fill="#89a5af" font-size="14" font-family="Menlo, monospace">showing Pareto-front candidates (sorted by point count)</text>"""
        + "\n".join(panels_svg)
        + """</svg>"""
    )
    output_path.write_text(svg)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--samples", nargs="*", default=DEFAULT_SAMPLES)
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT_DIR)
    parser.add_argument("--max-candidates-per-sample", type=int, default=8)
    args = parser.parse_args()

    args.output_dir.mkdir(parents=True, exist_ok=True)

    all_rows: list[SweepRow] = []
    rows_by_sample: dict[str, list[SweepRow]] = {}
    for sample in args.samples:
        print(f"sweeping {sample} ...")
        rows, summary = sweep_sample(sample)
        if not rows:
            print(f"  skipped ({sample} has no usable fix points)")
            continue
        all_rows.extend(rows)
        rows_by_sample[sample] = rows
        sample_front = pareto(rows)[: args.max_candidates_per_sample]
        path_json = args.output_dir / f"{Path(sample).stem}-sweep.json"
        path_json.write_text(json.dumps(summary, indent=2))
        raw, _ = load_points(EXPORT_DIR / sample)
        lon_scale = mean_lat_cos(raw)
        bounds = projected_bounds(raw)
        raw_screen = [map_point(point, bounds, lon_scale) for point in raw]
        render_sample_report(
            sample,
            raw,
            raw_screen,
            bounds,
            lon_scale,
            sample_front,
            args.output_dir / f"{Path(sample).stem}-sweep.svg",
        )
        print(f"  {len(rows)} configs, {len(sample_front)} Pareto (raw={len(raw)})")

    csv_path = args.output_dir / "sweep.csv"
    write_csv(csv_path, all_rows)

    decision = pick_default(rows_by_sample)
    (args.output_dir / "decision.json").write_text(json.dumps(decision, indent=2))

    print()
    print(f"CSV          : {csv_path}")
    print(f"decision     : {args.output_dir / 'decision.json'}")
    print(f"budget max_dev <= {MAX_DEV_BUDGET_PX}px")
    for idx, cand in enumerate(decision["candidates"][:5]):
        per = ", ".join(f"{s['sample']}={s['points']}pts/{s['max_dev_px']:.2f}px" for s in cand["per_sample"])
        print(f"  #{idx + 1}  {cand['algo']:<7} {cand['params']:<38} avg={cand['avg_points']:>5.1f}pts worst={cand['worst_max_dev_px']:.2f}px  [{per}]")


if __name__ == "__main__":
    main()
