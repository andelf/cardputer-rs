#!/usr/bin/env python3
from dataclasses import dataclass
from itertools import product

SCREEN_W = 240
SCREEN_H = 135
TITLE_W = 120
TITLE_H = 20
BODY_W = 180
BODY_H = 10
STATUS_W = 180
STATUS_H = 12
FOOTER_W = 180
FOOTER_H = 12
WAVEFORM_W = 200


@dataclass(frozen=True)
class Rect:
    name: str
    x: int
    y: int
    w: int
    h: int

    @property
    def x2(self) -> int:
        return self.x + self.w

    @property
    def y2(self) -> int:
        return self.y + self.h


def overlap(a: Rect, b: Rect) -> tuple[int, int, int]:
    x = max(0, min(a.x2, b.x2) - max(a.x, b.x))
    y = max(0, min(a.y2, b.y2) - max(a.y, b.y))
    return x, y, x * y


def text_box(name: str, x: int, baseline_y: int, w: int, h: int) -> Rect:
    return Rect(name, x, baseline_y - h, w, h)


def current_layout() -> list[Rect]:
    return [
        Rect("frame", 8, 6, 224, 121),
        text_box("title", 24, 30, TITLE_W, TITLE_H),
        Rect("filename_clear", 24, 30, 180, 10),
        text_box("filename", 24, 38, BODY_W, BODY_H),
        Rect("status_clear", 24, 42, 180, STATUS_H),
        text_box("status", 24, 52, BODY_W, BODY_H),
        Rect("divider", 18, 58, 202, 1),
        Rect("waveform", 20, 68, WAVEFORM_W, 28),
        text_box("hint", 24, 103, BODY_W, BODY_H),
        Rect("footer_clear", 24, 108, FOOTER_W, FOOTER_H),
        text_box("footer", 24, 116, FOOTER_W, BODY_H),
    ]


def dump_collisions(rects: list[Rect]) -> None:
    for i, a in enumerate(rects):
        for b in rects[i + 1 :]:
            x, y, area = overlap(a, b)
            if area and "frame" not in {a.name, b.name}:
                print(f"{a.name} overlaps {b.name}: {x}x{y} area={area}")


def search() -> tuple[int, int, int, int, int, int]:
    best = None

    for title_baseline, filename_baseline, waveform_y, waveform_h, hint_baseline, footer_y in product(
        range(28, 33),
        range(40, 47),
        range(64, 71),
        range(22, 29),
        range(100, 109),
        range(112, 119),
    ):
        rects = [
            text_box("title", 24, title_baseline, TITLE_W, TITLE_H),
            text_box("filename", 24, filename_baseline, BODY_W, BODY_H),
            Rect("status_clear", 24, 46, 180, STATUS_H),
            text_box("status", 24, 56, BODY_W, BODY_H),
            Rect("waveform", 20, waveform_y, WAVEFORM_W, waveform_h),
            text_box("hint", 24, hint_baseline, BODY_W, BODY_H),
            Rect("footer_clear", 24, footer_y, FOOTER_W, FOOTER_H),
            text_box("footer", 24, footer_y + 8, BODY_W, BODY_H),
        ]

        overlap_area = 0
        for i, a in enumerate(rects):
            for b in rects[i + 1 :]:
                overlap_area += overlap(a, b)[2]

        bounds = sum(
            max(0, -r.x) + max(0, -r.y) + max(0, r.x2 - SCREEN_W) + max(0, r.y2 - SCREEN_H)
            for r in rects
        )
        total = overlap_area * 1000 + bounds
        candidate = (total, title_baseline, filename_baseline, waveform_y, waveform_h, hint_baseline, footer_y)
        if best is None or candidate < best:
            best = candidate

    assert best is not None
    _, title_baseline, filename_baseline, waveform_y, waveform_h, hint_baseline, footer_y = best
    return title_baseline, filename_baseline, waveform_y, waveform_h, hint_baseline, footer_y


def main() -> None:
    print("Current collisions:")
    dump_collisions(current_layout())
    print()
    title_baseline, filename_baseline, waveform_y, waveform_h, hint_baseline, footer_y = search()
    print("Suggested layout:")
    print(f"  title_baseline={title_baseline}")
    print(f"  filename_baseline={filename_baseline}")
    print(f"  waveform_y={waveform_y}")
    print(f"  waveform_h={waveform_h}")
    print(f"  hint_baseline={hint_baseline}")
    print(f"  footer_y={footer_y}")


if __name__ == "__main__":
    main()
