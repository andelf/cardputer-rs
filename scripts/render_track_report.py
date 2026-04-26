#!/usr/bin/env python3
from __future__ import annotations

import argparse
import html
import json
import math
from pathlib import Path

WIDTH = 204
HEIGHT = 68
PAD_X = 2
PAD_Y = 2


def parse_coord_to_e7(text: str) -> int | None:
    if text == "--":
        return None
    parts = text.split()
    if len(parts) < 2:
        return None
    deg = int(parts[0])
    minutes = float(parts[1])
    direction = parts[2] if len(parts) >= 3 else ""
    decimal = deg + minutes / 60.0
    if direction in ("S", "W"):
        decimal = -decimal
    return int(round(decimal * 10_000_000))


def load_points(path: Path) -> tuple[list[tuple[int, int]], dict]:
    points: list[tuple[int, int]] = []
    total = fix = search = 0
    for line in path.open():
        total += 1
        item = json.loads(line)
        status = item.get("status", "")
        if status.startswith("FIX") and item.get("lat") != "--" and item.get("lon") != "--":
            lat = parse_coord_to_e7(item["lat"])
            lon = parse_coord_to_e7(item["lon"])
            if lat is None or lon is None:
                continue
            fix += 1
            points.append((lat, lon))
        elif status == "SEARCH":
            search += 1
    return points, {"total": total, "fix": fix, "search": search}


def _parse_int(value: str | None) -> int | None:
    if value is None or value == "--":
        return None
    try:
        return int(value)
    except ValueError:
        return None


def _parse_float(value: str | None) -> float | None:
    if value is None or value == "--":
        return None
    try:
        return float(str(value).split()[0])
    except (ValueError, IndexError):
        return None


def load_points_with_quality(path: Path) -> tuple[list[dict], dict]:
    """Load fix points together with quality metadata.

    Each returned entry carries lat_e7, lon_e7 plus whichever quality
    fields are present (sats, hdop, fix_type, fix_quality, speed).
    Missing fields are None. The meta dict also records which quality
    fields were present in the JSONL at all.
    """
    records: list[dict] = []
    total = fix = search = 0
    has_hdop = has_fix_type = has_fix_quality = False
    for line in path.open():
        total += 1
        item = json.loads(line)
        status = item.get("status", "")
        if not status.startswith("FIX") or item.get("lat") == "--" or item.get("lon") == "--":
            if status == "SEARCH":
                search += 1
            continue
        lat = parse_coord_to_e7(item["lat"])
        lon = parse_coord_to_e7(item["lon"])
        if lat is None or lon is None:
            continue
        fix += 1
        hdop = _parse_float(item.get("hdop"))
        fix_type = item.get("fix_type") if item.get("fix_type") not in (None, "--") else None
        fix_quality = item.get("fix_quality") if item.get("fix_quality") not in (None, "--") else None
        if hdop is not None:
            has_hdop = True
        if fix_type is not None:
            has_fix_type = True
        if fix_quality is not None:
            has_fix_quality = True
        records.append({
            "lat_e7": lat,
            "lon_e7": lon,
            "sats": _parse_int(item.get("sats")),
            "hdop": hdop,
            "fix_type": fix_type,
            "fix_quality": fix_quality,
            "speed_kmh": _parse_float(item.get("speed")),
            "status": status,
        })
    meta = {
        "total": total,
        "fix": fix,
        "search": search,
        "has_hdop": has_hdop,
        "has_fix_type": has_fix_type,
        "has_fix_quality": has_fix_quality,
    }
    return records, meta


def bounds_of(points: list[tuple[int, int]]) -> tuple[int, int, int, int]:
    min_lat = min(p[0] for p in points)
    max_lat = max(p[0] for p in points)
    min_lon = min(p[1] for p in points)
    max_lon = max(p[1] for p in points)
    if min_lat == max_lat:
        min_lat -= 10
        max_lat += 10
    if min_lon == max_lon:
        min_lon -= 10
        max_lon += 10
    return min_lat, max_lat, min_lon, max_lon


def mean_lat_cos(points: list[tuple[int, int]]) -> float:
    mean_lat = sum(p[0] for p in points) / len(points) / 10_000_000
    return max(0.01, math.cos(math.radians(mean_lat)))


def projected_bounds(points: list[tuple[int, int]]) -> tuple[float, float, float, float]:
    lon_scale = mean_lat_cos(points)
    xs = [p[1] * lon_scale for p in points]
    ys = [float(p[0]) for p in points]
    min_y = min(ys)
    max_y = max(ys)
    min_x = min(xs)
    max_x = max(xs)
    if min_y == max_y:
        min_y -= 10
        max_y += 10
    if min_x == max_x:
        min_x -= 10
        max_x += 10
    return min_y, max_y, min_x, max_x


def map_point(point: tuple[int, int], bounds: tuple[float, float, float, float], lon_scale: float) -> tuple[int, int]:
    min_lat, max_lat, min_lon, max_lon = bounds
    x_span = max(1.0, max_lon - min_lon)
    y_span = max(1.0, max_lat - min_lat)
    x_value = point[1] * lon_scale
    y_value = float(point[0])
    x = PAD_X + round(((x_value - min_lon) * (WIDTH - PAD_X * 2)) / x_span)
    y = HEIGHT - PAD_Y - round(((y_value - min_lat) * (HEIGHT - PAD_Y * 2)) / y_span)
    return (
        max(PAD_X, min(WIDTH - PAD_X, x)),
        max(PAD_Y, min(HEIGHT - PAD_Y, y)),
    )


def pixel_distance_sq(a: tuple[int, int], b: tuple[int, int]) -> int:
    dx = a[0] - b[0]
    dy = a[1] - b[1]
    return dx * dx + dy * dy


def triangle_area_twice(a: tuple[int, int], b: tuple[int, int], c: tuple[int, int]) -> int:
    return abs((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))


def perpendicular_distance(point: tuple[int, int], start: tuple[int, int], end: tuple[int, int]) -> float:
    dx = end[0] - start[0]
    dy = end[1] - start[1]
    if dx == 0 and dy == 0:
        return math.hypot(point[0] - start[0], point[1] - start[1])
    t = ((point[0] - start[0]) * dx + (point[1] - start[1]) * dy) / (dx * dx + dy * dy)
    px = start[0] + t * dx
    py = start[1] + t * dy
    return math.hypot(point[0] - px, point[1] - py)


def max_deviation(raw: list[tuple[int, int]], simplified: list[tuple[int, int]]) -> float:
    if len(raw) <= 1 or len(simplified) <= 1:
        return 0.0
    result = 0.0
    for point in raw:
        best = min(
            perpendicular_distance(point, simplified[i], simplified[i + 1])
            for i in range(len(simplified) - 1)
        )
        result = max(result, best)
    return result


def current_board(points: list[tuple[int, int]], max_points: int = 1024) -> tuple[list[tuple[int, int]], int]:
    if not points:
        return [], 0
    out: list[tuple[int, int]] = []
    compressed = 0
    lon_scale = mean_lat_cos(points)
    bounds = projected_bounds(points)
    for point in points:
        if out:
            if pixel_distance_sq(map_point(out[-1], bounds, lon_scale), map_point(point, bounds, lon_scale)) <= 1:
                out[-1] = point
                compressed += 1
                continue
        out.append(point)
        if len(out) > max_points:
            reduced = [out[0]] + [out[i] for i in range(2, len(out) - 1, 2)] + [out[-1]]
            compressed += len(out) - len(reduced)
            out = reduced
    return out, compressed


def rdp(points: list[tuple[int, int]], epsilon: float) -> list[tuple[int, int]]:
    if len(points) <= 2:
        return points[:]
    keep = [False] * len(points)
    keep[0] = True
    keep[-1] = True
    stack = [(0, len(points) - 1)]
    while stack:
        start, end = stack.pop()
        best_dist = -1.0
        best_index = -1
        for idx in range(start + 1, end):
            dist = perpendicular_distance(points[idx], points[start], points[end])
            if dist > best_dist:
                best_dist = dist
                best_index = idx
        if best_dist > epsilon and best_index > 0:
            keep[best_index] = True
            stack.append((start, best_index))
            stack.append((best_index, end))
    return [point for point, yes in zip(points, keep) if yes]


def vw(points: list[tuple[int, int]], target_points: int) -> list[tuple[int, int]]:
    if len(points) <= target_points:
        return points[:]
    work = points[:]
    while len(work) > target_points:
        best_index = 1
        best_area = 1 << 60
        for idx in range(1, len(work) - 1):
            area = triangle_area_twice(work[idx - 1], work[idx], work[idx + 1])
            if area < best_area:
                best_area = area
                best_index = idx
        work.pop(best_index)
    return work


def hybrid(points: list[tuple[int, int]], target_points: int, pixel_tol: float = 1.0, turn_tol: float = 1.2) -> list[tuple[int, int]]:
    if len(points) <= 2:
        return points[:]
    lon_scale = mean_lat_cos(points)
    bounds = projected_bounds(points)
    out = [points[0]]
    last_pix = map_point(points[0], bounds, lon_scale)
    for point in points[1:]:
        pix = map_point(point, bounds, lon_scale)
        dist = math.hypot(pix[0] - last_pix[0], pix[1] - last_pix[1])
        if dist <= pixel_tol:
            out[-1] = point
            last_pix = pix
            continue
        if len(out) >= 2:
            prev_pix = map_point(out[-2], bounds, lon_scale)
            area = triangle_area_twice(prev_pix, last_pix, pix) / 2.0
            if area <= turn_tol:
                out[-1] = point
                last_pix = pix
                continue
        out.append(point)
        last_pix = pix

    screen_points = [map_point(point, bounds, lon_scale) for point in out]
    epsilon = 0.8
    simplified = screen_points
    while len(simplified) > target_points:
        simplified = rdp(screen_points, epsilon)
        epsilon += 0.4

    selected = set(simplified)
    result: list[tuple[int, int]] = []
    for point in out:
        mapped = map_point(point, bounds, lon_scale)
        if mapped in selected:
            result.append(point)
            selected.discard(mapped)
    return result


def polyline(points: list[tuple[int, int]]) -> str:
    return " ".join(f"{x},{y}" for x, y in points)


def panel_svg(
    x0: int,
    y0: int,
    title: str,
    subtitle: str,
    raw: list[tuple[int, int]],
    simp: list[tuple[int, int]],
    deviation: float,
) -> str:
    panel_w = 580
    panel_h = 290
    inner_x = x0 + 24
    inner_y = y0 + 64
    scale = 2.4
    raw_line = polyline([(inner_x + x * scale, inner_y + y * scale) for x, y in raw])
    simp_line = polyline([(inner_x + x * scale, inner_y + y * scale) for x, y in simp])
    start = simp[0] if simp else (0, 0)
    end = simp[-1] if simp else (0, 0)
    sx, sy = inner_x + start[0] * scale, inner_y + start[1] * scale
    ex, ey = inner_x + end[0] * scale, inner_y + end[1] * scale
    return f"""
    <g>
      <rect x="{x0}" y="{y0}" width="{panel_w}" height="{panel_h}" rx="18" fill="#132028" stroke="#2f4652"/>
      <text x="{x0 + 20}" y="{y0 + 30}" fill="#dcecf1" font-size="20" font-family="Menlo, monospace">{html.escape(title)}</text>
      <text x="{x0 + 20}" y="{y0 + 52}" fill="#89a5af" font-size="12" font-family="Menlo, monospace">{html.escape(subtitle)}</text>
      <text x="{x0 + panel_w - 20}" y="{y0 + 30}" text-anchor="end" fill="#89a5af" font-size="12" font-family="Menlo, monospace">pts {len(simp)} / dev {deviation:.2f}px</text>
      <rect x="{inner_x}" y="{inner_y}" width="{WIDTH * scale}" height="{HEIGHT * scale}" rx="12" fill="#102029" stroke="#2f4652"/>
      <line x1="{inner_x + WIDTH * scale / 2}" y1="{inner_y}" x2="{inner_x + WIDTH * scale / 2}" y2="{inner_y + HEIGHT * scale}" stroke="#223843" stroke-width="1"/>
      <line x1="{inner_x}" y1="{inner_y + HEIGHT * scale / 2}" x2="{inner_x + WIDTH * scale}" y2="{inner_y + HEIGHT * scale / 2}" stroke="#223843" stroke-width="1"/>
      <polyline points="{raw_line}" fill="none" stroke="#7b9098" stroke-opacity="0.25" stroke-width="1.3"/>
      <polyline points="{simp_line}" fill="none" stroke="#4cd08a" stroke-width="3"/>
      <circle cx="{sx}" cy="{sy}" r="5" fill="#5fd8ff"/>
      <circle cx="{ex}" cy="{ey}" r="6" fill="#ffd85f"/>
    </g>
    """


def build_svg(sample_name: str, raw_points: list[tuple[int, int]], panels: list[dict]) -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="1220" height="1280" viewBox="0 0 1220 1280">
      <rect width="1220" height="1280" fill="#0d1418"/>
      <text x="40" y="48" fill="#dcecf1" font-size="34" font-family="Menlo, monospace">GPS Track Lab • {html.escape(sample_name)}</text>
      <text x="40" y="78" fill="#89a5af" font-size="16" font-family="Menlo, monospace">基于真实样本的轨迹简化对比图，目标是为 204×68 视口选出更适合板端展示的算法。</text>
      <text x="40" y="102" fill="#89a5af" font-size="16" font-family="Menlo, monospace">本图已按 mean latitude 做经度比例修正：x = lon × cos(mean_lat)</text>
      <text x="40" y="110" fill="#89a5af" font-size="16" font-family="Menlo, monospace">raw fix points = {len(raw_points)}</text>
      {panel_svg(40, 150, panels[0]["title"], panels[0]["subtitle"], panels[0]["raw"], panels[0]["simp"], panels[0]["deviation"])}
      {panel_svg(620, 150, panels[1]["title"], panels[1]["subtitle"], panels[1]["raw"], panels[1]["simp"], panels[1]["deviation"])}
      {panel_svg(40, 460, panels[2]["title"], panels[2]["subtitle"], panels[2]["raw"], panels[2]["simp"], panels[2]["deviation"])}
      {panel_svg(620, 460, panels[3]["title"], panels[3]["subtitle"], panels[3]["raw"], panels[3]["simp"], panels[3]["deviation"])}
      {panel_svg(40, 770, panels[4]["title"], panels[4]["subtitle"], panels[4]["raw"], panels[4]["simp"], panels[4]["deviation"])}
      <text x="40" y="1130" fill="#89a5af" font-size="16" font-family="Menlo, monospace">Raw Full: 无删减原始轨迹，只做比例修正</text>
      <text x="40" y="1160" fill="#89a5af" font-size="16" font-family="Menlo, monospace">Legacy Board: VW 上板之前的旧算法近似复现</text>
      <text x="40" y="1190" fill="#89a5af" font-size="16" font-family="Menlo, monospace">RDP Screen: 纯屏幕空间 RDP，点数很少，易丢语义</text>
      <text x="40" y="1220" fill="#89a5af" font-size="16" font-family="Menlo, monospace">VW Screen (Current): 当前板端算法，固定点数上限下更稳定</text>
      <text x="40" y="1250" fill="#89a5af" font-size="16" font-family="Menlo, monospace">Hybrid Screen: 屏幕近点合并 + 低转角替换 + 自适应 RDP 收尾</text>
    </svg>"""


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", default="tmp/httpd-export/GPS0005.JSL")
    parser.add_argument("--output-dir", default="tmp/track-report")
    args = parser.parse_args()

    input_path = Path(args.input)
    output_dir = Path(args.output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)

    points, meta = load_points(input_path)
    lon_scale = mean_lat_cos(points)
    bounds = projected_bounds(points)
    raw_screen = [map_point(point, bounds, lon_scale) for point in points]

    current_points, _ = current_board(points, 1024)
    current_screen = [map_point(point, bounds, lon_scale) for point in current_points]
    rdp_screen = rdp(raw_screen, 1.5)
    vw_screen = vw(raw_screen, 80)
    hybrid_points = hybrid(points, 80)
    hybrid_screen = [map_point(point, bounds, lon_scale) for point in hybrid_points]

    panels = [
        {
            "title": "Raw Full",
            "subtitle": f"{len(raw_screen)} pts",
            "raw": raw_screen,
            "simp": raw_screen,
            "deviation": 0.0,
        },
        {
            "title": "Legacy Board",
            "subtitle": f"{len(current_screen)} pts",
            "raw": raw_screen,
            "simp": current_screen,
            "deviation": max_deviation(raw_screen, current_screen),
        },
        {
            "title": "RDP Screen",
            "subtitle": f"{len(rdp_screen)} pts @ 1.5px",
            "raw": raw_screen,
            "simp": rdp_screen,
            "deviation": max_deviation(raw_screen, rdp_screen),
        },
        {
            "title": "VW Screen (Current)",
            "subtitle": f"{len(vw_screen)} pts",
            "raw": raw_screen,
            "simp": vw_screen,
            "deviation": max_deviation(raw_screen, vw_screen),
        },
        {
            "title": "Hybrid Screen",
            "subtitle": f"{len(hybrid_screen)} pts",
            "raw": raw_screen,
            "simp": hybrid_screen,
            "deviation": max_deviation(raw_screen, hybrid_screen),
        },
    ]

    svg = build_svg(input_path.name, points, panels)
    svg_path = output_dir / f"{input_path.stem}-track-report.svg"
    svg_path.write_text(svg)
    summary = {
        "sample": input_path.name,
        "meta": meta,
        "projection": "lon * cos(mean_lat)",
        "panels": [
            {
                "title": panel["title"],
                "points": len(panel["simp"]),
                "deviation_px": round(panel["deviation"], 3),
            }
            for panel in panels
        ],
    }
    (output_dir / f"{input_path.stem}-track-report.json").write_text(json.dumps(summary, indent=2))
    print(svg_path)


if __name__ == "__main__":
    main()
