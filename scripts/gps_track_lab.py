#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parents[1]
EXPORT_DIR = ROOT / "tmp" / "httpd-export"
DEFAULT_FILE = "GPS0005.JSL"


HTML = """<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>GPS Track Lab</title>
  <style>
    :root {
      --bg: #0d1418;
      --panel: #132028;
      --panel-2: #1b2e38;
      --text: #dcecf1;
      --muted: #89a5af;
      --accent: #f4b000;
      --line: #2f4652;
      --good: #4cd08a;
      --bad: #ff6a5c;
      --raw: #7b9098;
      --end: #ffd85f;
      --start: #5fd8ff;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      background:
        radial-gradient(circle at top left, rgba(244,176,0,0.08), transparent 28%),
        radial-gradient(circle at bottom right, rgba(95,216,255,0.08), transparent 24%),
        var(--bg);
      color: var(--text);
      font: 14px/1.45 ui-monospace, SFMono-Regular, Menlo, monospace;
    }
    .wrap {
      width: min(1400px, calc(100vw - 24px));
      margin: 18px auto 28px;
    }
    .hero {
      display: flex;
      justify-content: space-between;
      align-items: end;
      gap: 16px;
      margin-bottom: 16px;
    }
    h1 {
      margin: 0;
      font-size: 24px;
      letter-spacing: 0.02em;
    }
    .sub { color: var(--muted); margin-top: 6px; }
    .controls, .summary {
      background: rgba(19,32,40,0.85);
      border: 1px solid var(--line);
      border-radius: 14px;
      padding: 14px;
      backdrop-filter: blur(8px);
    }
    .controls {
      display: grid;
      grid-template-columns: repeat(5, minmax(0, 1fr));
      gap: 12px;
      margin-bottom: 14px;
    }
    .control label {
      display: block;
      color: var(--muted);
      font-size: 12px;
      margin-bottom: 6px;
    }
    .control input, .control select {
      width: 100%;
      background: var(--panel-2);
      color: var(--text);
      border: 1px solid var(--line);
      border-radius: 10px;
      padding: 8px 10px;
      font: inherit;
    }
    .summary {
      display: grid;
      grid-template-columns: repeat(6, minmax(0, 1fr));
      gap: 10px;
      margin-bottom: 14px;
    }
    .metric {
      background: rgba(27,46,56,0.7);
      border: 1px solid var(--line);
      border-radius: 12px;
      padding: 10px 12px;
    }
    .metric .label { color: var(--muted); font-size: 12px; }
    .metric .value { font-size: 18px; margin-top: 4px; }
    .panels {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: 14px;
    }
    .panel {
      background: rgba(19,32,40,0.85);
      border: 1px solid var(--line);
      border-radius: 14px;
      padding: 12px;
    }
    .panel-head {
      display: flex;
      justify-content: space-between;
      gap: 8px;
      align-items: baseline;
      margin-bottom: 10px;
    }
    .panel-title { font-size: 15px; }
    .panel-stat { color: var(--muted); font-size: 12px; text-align: right; }
    canvas {
      width: 100%;
      aspect-ratio: 204 / 68;
      background: linear-gradient(180deg, #102029, #0d171d);
      border: 1px solid var(--line);
      border-radius: 10px;
      image-rendering: pixelated;
      display: block;
    }
    .legend {
      display: flex;
      gap: 14px;
      margin-top: 10px;
      color: var(--muted);
      font-size: 12px;
      flex-wrap: wrap;
    }
    .dot {
      width: 10px;
      height: 10px;
      display: inline-block;
      border-radius: 999px;
      margin-right: 6px;
      vertical-align: middle;
    }
    .note {
      margin-top: 14px;
      color: var(--muted);
      background: rgba(19,32,40,0.85);
      border: 1px solid var(--line);
      border-radius: 14px;
      padding: 12px 14px;
    }
    @media (max-width: 980px) {
      .controls, .summary, .panels { grid-template-columns: 1fr; }
      .hero { display: block; }
    }
  </style>
</head>
<body>
  <div class="wrap">
    <div class="hero">
      <div>
        <h1>GPS Track Lab</h1>
        <div class="sub">基于导出的 JSONL 样本，对比轨迹简化和渲染效果，先把算法在桌面上调对，再回灌板端。</div>
      </div>
      <div class="sub" id="status">loading…</div>
    </div>

    <div class="controls">
      <div class="control">
        <label for="file">样本文件</label>
        <select id="file"></select>
      </div>
      <div class="control">
        <label for="rdp">RDP epsilon(px)</label>
        <input id="rdp" type="number" value="1.5" min="0.2" step="0.1">
      </div>
      <div class="control">
        <label for="streamPixel">屏幕像素合并阈值(px)</label>
        <input id="streamPixel" type="number" value="1.0" min="0.5" step="0.5">
      </div>
      <div class="control">
        <label for="streamTurn">转角保留阈值(像素面积)</label>
        <input id="streamTurn" type="number" value="1.2" min="0.2" step="0.2">
      </div>
      <div class="control">
        <label for="maxPoints">目标上限</label>
        <input id="maxPoints" type="number" value="1024" min="64" step="64">
      </div>
    </div>

    <div class="summary" id="summary"></div>
    <div class="panels" id="panels"></div>
    <div class="note" id="note"></div>
  </div>

  <script>
    const WIDTH = 204;
    const HEIGHT = 68;
    const PANELS = [
      { key: 'raw', title: 'Raw', subtitle: '原始有效点' },
      { key: 'current', title: 'Current Board', subtitle: '当前板端算法复现' },
      { key: 'rdp', title: 'RDP Screen', subtitle: '屏幕空间 RDP' },
      { key: 'vw', title: 'VW Screen', subtitle: '屏幕空间 Visvalingam-Whyatt' },
      { key: 'hybrid', title: 'Hybrid Screen', subtitle: '屏幕合并 + 自适应 RDP' },
    ];

    const state = {
      files: [],
      selected: null,
      sample: null,
    };

    function qs(id) { return document.getElementById(id); }

    function fmtInt(n) { return new Intl.NumberFormat('en-US').format(n); }

    async function loadFiles() {
      const res = await fetch('/api/files');
      const files = await res.json();
      state.files = files;
      const select = qs('file');
      select.innerHTML = '';
      for (const name of files) {
        const option = document.createElement('option');
        option.value = name;
        option.textContent = name;
        select.appendChild(option);
      }
      state.selected = files.includes('GPS0005.JSL') ? 'GPS0005.JSL' : files[0];
      select.value = state.selected;
    }

    async function loadSample(name) {
      qs('status').textContent = `loading ${name}…`;
      const res = await fetch(`/api/sample?name=${encodeURIComponent(name)}`);
      state.sample = await res.json();
      state.selected = name;
      qs('status').textContent = `${name} loaded`;
      render();
    }

    function getParams() {
      return {
        rdp: Number(qs('rdp').value),
        streamPixel: Number(qs('streamPixel').value),
        streamTurn: Number(qs('streamTurn').value),
        maxPoints: Number(qs('maxPoints').value),
      };
    }

    function boundsOf(points) {
      let minLat = Infinity, maxLat = -Infinity, minLon = Infinity, maxLon = -Infinity;
      for (const p of points) {
        minLat = Math.min(minLat, p.lat_e7);
        maxLat = Math.max(maxLat, p.lat_e7);
        minLon = Math.min(minLon, p.lon_e7);
        maxLon = Math.max(maxLon, p.lon_e7);
      }
      if (minLat === maxLat) { minLat -= 10; maxLat += 10; }
      if (minLon === maxLon) { minLon -= 10; maxLon += 10; }
      return { minLat, maxLat, minLon, maxLon };
    }

    function mapToScreen(point, bounds) {
      const xSpan = Math.max(1, bounds.maxLon - bounds.minLon);
      const ySpan = Math.max(1, bounds.maxLat - bounds.minLat);
      const x = 2 + Math.round(((point.lon_e7 - bounds.minLon) * 200) / xSpan);
      const y = 66 - Math.round(((point.lat_e7 - bounds.minLat) * 64) / ySpan);
      return { x: Math.max(2, Math.min(202, x)), y: Math.max(2, Math.min(66, y)) };
    }

    function closePoints(a, b, tolerance) {
      return Math.abs(a.lat_e7 - b.lat_e7) <= tolerance && Math.abs(a.lon_e7 - b.lon_e7) <= tolerance;
    }

    function closeToSegment(a, b, c, tolerance) {
      const abLat = b.lat_e7 - a.lat_e7;
      const abLon = b.lon_e7 - a.lon_e7;
      const acLat = c.lat_e7 - a.lat_e7;
      const acLon = c.lon_e7 - a.lon_e7;
      const cross = Math.abs(abLat * acLon - abLon * acLat);
      const length = Math.max(Math.abs(abLat), Math.abs(abLon), 1);
      return cross / length <= tolerance;
    }

    function compressEvenPoints(points) {
      if (points.length < 3) return [];
      const out = [points[0]];
      for (let i = 2; i + 1 < points.length; i += 2) out.push(points[i]);
      out.push(points[points.length - 1]);
      return out;
    }

    function currentBoard(points, maxPoints) {
      const out = [];
      let compressed = 0;
      for (const p of points) {
        if (out.length > 0 && closePoints(out[out.length - 1], p, 100)) {
          compressed += 1;
          continue;
        }
        if (out.length >= 2 && closeToSegment(out[out.length - 2], out[out.length - 1], p, 100)) {
          out[out.length - 1] = p;
          compressed += 1;
          continue;
        }
        if (out.length === maxPoints) {
          const reduced = compressEvenPoints(out);
          out.length = 0;
          out.push(...reduced);
          compressed += maxPoints / 2;
        }
        out.push(p);
      }
      return { points: out, compressed };
    }

    function perpendicularDistance(point, start, end) {
      const dx = end.x - start.x;
      const dy = end.y - start.y;
      if (dx === 0 && dy === 0) return Math.hypot(point.x - start.x, point.y - start.y);
      const t = ((point.x - start.x) * dx + (point.y - start.y) * dy) / (dx * dx + dy * dy);
      const px = start.x + t * dx;
      const py = start.y + t * dy;
      return Math.hypot(point.x - px, point.y - py);
    }

    function rdp(points, epsilon) {
      if (points.length <= 2) return points.slice();
      const keep = new Uint8Array(points.length);
      keep[0] = 1;
      keep[points.length - 1] = 1;
      const stack = [[0, points.length - 1]];
      while (stack.length) {
        const [start, end] = stack.pop();
        let maxDist = -1;
        let index = -1;
        for (let i = start + 1; i < end; i++) {
          const d = perpendicularDistance(points[i], points[start], points[end]);
          if (d > maxDist) {
            maxDist = d;
            index = i;
          }
        }
        if (maxDist > epsilon && index > 0) {
          keep[index] = 1;
          stack.push([start, index], [index, end]);
        }
      }
      return points.filter((_, i) => keep[i]);
    }

    function vw(points, maxPoints) {
      if (points.length <= maxPoints) return points.slice();
      const work = points.map((p) => ({ ...p }));
      while (work.length > maxPoints) {
        let bestIndex = 1;
        let bestArea = Infinity;
        for (let i = 1; i < work.length - 1; i++) {
          const a = work[i - 1];
          const b = work[i];
          const c = work[i + 1];
          const tri = Math.abs((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)) / 2;
          if (tri < bestArea) {
            bestArea = tri;
            bestIndex = i;
          }
        }
        work.splice(bestIndex, 1);
      }
      return work;
    }

    function pixelArea(prev, curr, next) {
      return Math.abs((curr.x - prev.x) * (next.y - prev.y) - (curr.y - prev.y) * (next.x - prev.x)) / 2;
    }

    function hybrid(points, maxPoints, pixelTol, turnTol) {
      if (points.length <= 2) return { points: points.slice(), compressed: 0 };
      const bounds = boundsOf(points);
      const out = [points[0]];
      let compressed = 0;
      let lastPix = mapToScreen(points[0], bounds);

      for (let i = 1; i < points.length; i++) {
        const p = points[i];
        const pix = mapToScreen(p, bounds);
        const dist = Math.hypot(pix.x - lastPix.x, pix.y - lastPix.y);
        if (dist <= pixelTol) {
          out[out.length - 1] = p;
          lastPix = pix;
          compressed += 1;
          continue;
        }
        if (out.length >= 2) {
          const prevPix = mapToScreen(out[out.length - 2], bounds);
          const area = pixelArea(prevPix, lastPix, pix);
          if (area <= turnTol) {
            out[out.length - 1] = p;
            lastPix = pix;
            compressed += 1;
            continue;
          }
        }
        out.push(p);
        lastPix = pix;
      }

      let screenPoints = out.map((p) => ({ ...mapToScreen(p, bounds), ref: p }));
      let epsilon = 0.8;
      while (screenPoints.length > maxPoints) {
        screenPoints = rdp(screenPoints, epsilon);
        epsilon += 0.4;
      }
      return { points: screenPoints.map((p) => p.ref), compressed: compressed + (out.length - screenPoints.length) };
    }

    function maxDeviation(rawPoints, simplifiedPoints) {
      if (rawPoints.length <= 1 || simplifiedPoints.length <= 1) return 0;
      let max = 0;
      for (const p of rawPoints) {
        let best = Infinity;
        for (let i = 0; i < simplifiedPoints.length - 1; i++) {
          best = Math.min(best, perpendicularDistance(p, simplifiedPoints[i], simplifiedPoints[i + 1]));
        }
        if (!Number.isFinite(best)) best = 0;
        max = Math.max(max, best);
      }
      return max;
    }

    function renderSummary(sample, variants) {
      const summary = qs('summary');
      const bounds = boundsOf(sample.points);
      const latSpan = (bounds.maxLat - bounds.minLat) / 1e7;
      const lonSpan = (bounds.maxLon - bounds.minLon) / 1e7;
      const candidates = Object.entries(variants)
        .filter(([key]) => key !== 'raw')
        .sort((a, b) => a[1].deviation - b[1].deviation || a[1].points.length - b[1].points.length);
      const metrics = [
        ['样本', sample.name],
        ['总行数', fmtInt(sample.meta.total_lines)],
        ['有效 FIX', fmtInt(sample.points.length)],
        ['纬度跨度', latSpan.toFixed(6) + '°'],
        ['经度跨度', lonSpan.toFixed(6) + '°'],
        ['当前最佳', candidates[0][0]],
      ];
      summary.innerHTML = metrics.map(([label, value]) => `
        <div class="metric">
          <div class="label">${label}</div>
          <div class="value">${value}</div>
        </div>`).join('');
    }

    function renderPanel(panel, rawPoints, simplifiedPoints, compressed, deviation) {
      const card = document.createElement('div');
      card.className = 'panel';
      const title = document.createElement('div');
      title.className = 'panel-head';
      title.innerHTML = `
        <div>
          <div class="panel-title">${panel.title}</div>
          <div class="sub">${panel.subtitle}</div>
        </div>
        <div class="panel-stat">points ${fmtInt(simplifiedPoints.length)} / compressed ${fmtInt(compressed)} / dev ${deviation.toFixed(2)}px</div>`;
      card.appendChild(title);

      const canvas = document.createElement('canvas');
      canvas.width = WIDTH;
      canvas.height = HEIGHT;
      card.appendChild(canvas);

      const legend = document.createElement('div');
      legend.className = 'legend';
      legend.innerHTML = `
        <span><span class="dot" style="background: var(--raw)"></span>raw</span>
        <span><span class="dot" style="background: var(--good)"></span>simplified</span>
        <span><span class="dot" style="background: var(--start)"></span>start</span>
        <span><span class="dot" style="background: var(--end)"></span>end</span>`;
      card.appendChild(legend);

      const ctx = canvas.getContext('2d');
      ctx.clearRect(0, 0, WIDTH, HEIGHT);
      ctx.fillStyle = '#102029';
      ctx.fillRect(0, 0, WIDTH, HEIGHT);
      ctx.strokeStyle = '#223843';
      ctx.lineWidth = 1;
      ctx.strokeRect(0.5, 0.5, WIDTH - 1, HEIGHT - 1);
      ctx.beginPath();
      ctx.moveTo(WIDTH / 2, 0);
      ctx.lineTo(WIDTH / 2, HEIGHT);
      ctx.moveTo(0, HEIGHT / 2);
      ctx.lineTo(WIDTH, HEIGHT / 2);
      ctx.stroke();

      const bounds = boundsOf(rawPoints.length ? rawPoints : simplifiedPoints);
      const mappedRaw = rawPoints.map((p) => mapToScreen(p, bounds));
      const mapped = simplifiedPoints.map((p) => mapToScreen(p, bounds));

      if (mappedRaw.length > 1) {
        ctx.strokeStyle = '#6f8590';
        ctx.globalAlpha = 0.22;
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.moveTo(mappedRaw[0].x, mappedRaw[0].y);
        for (const p of mappedRaw.slice(1)) ctx.lineTo(p.x, p.y);
        ctx.stroke();
        ctx.globalAlpha = 1;
      }
      if (mapped.length > 1) {
        ctx.strokeStyle = '#4cd08a';
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.moveTo(mapped[0].x, mapped[0].y);
        for (const p of mapped.slice(1)) ctx.lineTo(p.x, p.y);
        ctx.stroke();
      }
      if (mapped.length) {
        const first = mapped[0];
        const last = mapped[mapped.length - 1];
        ctx.fillStyle = '#5fd8ff';
        ctx.beginPath();
        ctx.arc(first.x, first.y, 3, 0, Math.PI * 2);
        ctx.fill();
        ctx.fillStyle = '#ffd85f';
        ctx.beginPath();
        ctx.arc(last.x, last.y, 3.5, 0, Math.PI * 2);
        ctx.fill();
      }
      return card;
    }

    function render() {
      if (!state.sample) return;
      const params = getParams();
      const raw = state.sample.points;
      const current = currentBoard(raw, params.maxPoints);
      const bounds = boundsOf(raw);
      const screenRaw = raw.map((p) => ({ ...mapToScreen(p, bounds), ref: p }));
      let rdpPoints = rdp(screenRaw, params.rdp).map((p) => p.ref);
      if (rdpPoints.length > params.maxPoints) {
        let epsilon = params.rdp;
        let curr = screenRaw;
        while (curr.length > params.maxPoints) {
          epsilon += 0.3;
          curr = rdp(screenRaw, epsilon);
        }
        rdpPoints = curr.map((p) => p.ref);
      }
      const vwPoints = vw(screenRaw, params.maxPoints).map((p) => p.ref);
      const hybridResult = hybrid(raw, params.maxPoints, params.streamPixel, params.streamTurn);

      const variants = {
        raw: { points: raw, compressed: 0 },
        current,
        rdp: { points: rdpPoints, compressed: raw.length - rdpPoints.length },
        vw: { points: vwPoints, compressed: raw.length - vwPoints.length },
        hybrid: hybridResult,
      };

      const rawScreen = raw.map((p) => mapToScreen(p, bounds));
      for (const variant of Object.values(variants)) {
        variant.deviation = maxDeviation(rawScreen, variant.points.map((p) => mapToScreen(p, bounds)));
      }

      renderSummary(state.sample, variants);
      const panels = qs('panels');
      panels.innerHTML = '';
      for (const panel of PANELS) {
        panels.appendChild(
          renderPanel(
            panel,
            raw,
            variants[panel.key].points,
            variants[panel.key].compressed,
            variants[panel.key].deviation,
          )
        );
      }

      qs('note').innerHTML =
        `当前样本 <strong>${state.sample.name}</strong> 的有效 FIX 点数是 <strong>${fmtInt(raw.length)}</strong>。` +
        ` 当前板端算法会优先做近点合并、三点共线替换，再在超出上限时做“隔点压缩”；` +
        ` 这个页面的 Hybrid 版改成“屏幕像素合并 + 低转角替换 + 自适应 RDP 收尾”，更贴近最终显示质量。`;
    }

    async function init() {
      await loadFiles();
      qs('file').addEventListener('change', (e) => loadSample(e.target.value));
      for (const id of ['rdp', 'streamPixel', 'streamTurn', 'maxPoints']) {
        qs(id).addEventListener('input', render);
      }
      await loadSample(state.selected);
    }

    init().catch((err) => {
      console.error(err);
      qs('status').textContent = 'load failed';
    });
  </script>
</body>
</html>
"""


def parse_coord_to_e7(text: str, degree_digits: int) -> int | None:
    if text == "--":
        return None
    parts = text.split()
    if len(parts) < 2:
        return None
    try:
        deg = int(parts[0])
        minutes = float(parts[1])
    except ValueError:
        return None
    direction = parts[2] if len(parts) >= 3 else ""
    decimal = deg + minutes / 60.0
    if direction in ("S", "W"):
        decimal = -decimal
    return int(round(decimal * 10_000_000))


def load_sample(name: str) -> dict:
    target = (EXPORT_DIR / name).resolve()
    if target.parent != EXPORT_DIR.resolve() or not target.exists():
      raise FileNotFoundError(name)
    points = []
    total = 0
    fix = 0
    search = 0
    with target.open() as f:
        for raw in f:
            total += 1
            item = json.loads(raw)
            status = item.get("status", "")
            if status.startswith("FIX") and item.get("lat") != "--" and item.get("lon") != "--":
                lat_e7 = parse_coord_to_e7(item["lat"], 2)
                lon_e7 = parse_coord_to_e7(item["lon"], 3)
                if lat_e7 is None or lon_e7 is None:
                    continue
                fix += 1
                points.append({
                    "lat_e7": lat_e7,
                    "lon_e7": lon_e7,
                    "utc": item.get("utc"),
                    "status": status,
                    "sats": item.get("sats"),
                    "speed": item.get("speed"),
                    "seq": item.get("seq"),
                })
            elif status == "SEARCH":
                search += 1
    return {
        "name": name,
        "points": points,
        "meta": {
            "total_lines": total,
            "fix_lines": fix,
            "search_lines": search,
        },
    }


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt: str, *args) -> None:
        return

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        if parsed.path == "/":
            self.respond(HTTPStatus.OK, "text/html; charset=utf-8", HTML.encode())
            return
        if parsed.path == "/api/files":
            files = sorted(p.name for p in EXPORT_DIR.glob("GPS*.JSL"))
            self.respond_json(files)
            return
        if parsed.path == "/api/sample":
            query = parse_qs(parsed.query)
            name = query.get("name", [DEFAULT_FILE])[0]
            try:
                payload = load_sample(name)
            except FileNotFoundError:
                self.respond_json({"error": "file not found"}, HTTPStatus.NOT_FOUND)
                return
            self.respond_json(payload)
            return
        self.respond_json({"error": "not found"}, HTTPStatus.NOT_FOUND)

    def respond(self, status: HTTPStatus, content_type: str, body: bytes) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def respond_json(self, obj: object, status: HTTPStatus = HTTPStatus.OK) -> None:
        self.respond(status, "application/json; charset=utf-8", json.dumps(obj).encode())


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8124)
    args = parser.parse_args()

    if not EXPORT_DIR.exists():
        raise SystemExit(f"missing export dir: {EXPORT_DIR}")

    httpd = ThreadingHTTPServer((args.host, args.port), Handler)
    print(f"serving GPS Track Lab at http://{args.host}:{args.port}")
    httpd.serve_forever()


if __name__ == "__main__":
    main()
