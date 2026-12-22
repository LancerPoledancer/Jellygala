#!/usr/bin/env python3
"""Generate the raster UI assets for Jellygala.

Everything here is original artwork drawn with Cairo: 9-slice panel frames,
a film-grain tile, the keyhole-sunburst sigil, and the application icon.

Usage: python3 tools/make_ui_assets.py
"""

import math
import os
import random

import cairo

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GALA_UI = os.path.join(ROOT, "assets", "skins", "gala", "ui")
PACKAGING = os.path.join(ROOT, "packaging")


def hex_rgb(value):
    value = value.lstrip("#")
    return tuple(int(value[i : i + 2], 16) / 255 for i in (0, 2, 4))


def chamfer_path(ctx, x, y, w, h, cut):
    ctx.new_sub_path()
    ctx.move_to(x + cut, y)
    ctx.line_to(x + w - cut, y)
    ctx.line_to(x + w, y + cut)
    ctx.line_to(x + w, y + h - cut)
    ctx.line_to(x + w - cut, y + h)
    ctx.line_to(x + cut, y + h)
    ctx.line_to(x, y + h - cut)
    ctx.line_to(x, y + cut)
    ctx.close_path()


def draw_diamond(ctx, cx, cy, radius):
    ctx.new_sub_path()
    ctx.move_to(cx, cy - radius)
    ctx.line_to(cx + radius, cy)
    ctx.line_to(cx, cy + radius)
    ctx.line_to(cx - radius, cy)
    ctx.close_path()


def frame(path, brass, inner_alpha=0.42, cut=14, size=96, slice_px=32):
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surface)
    ctx.set_line_join(cairo.LINE_JOIN_MITER)

    r, g, b = hex_rgb(brass)

    # Outer brass rule.
    ctx.set_source_rgba(r, g, b, 0.95)
    ctx.set_line_width(1.6)
    chamfer_path(ctx, 1, 1, size - 2, size - 2, cut)
    ctx.stroke()

    # Inner hairline.
    inset = 7
    ctx.set_source_rgba(r, g, b, inner_alpha)
    ctx.set_line_width(1.0)
    chamfer_path(
        ctx, inset, inset, size - inset * 2, size - inset * 2, max(cut - 5, 4)
    )
    ctx.stroke()

    # Corner ticks, kept inside the 9-slice corner squares.
    tick = 5
    ctx.set_source_rgba(r, g, b, 0.9)
    for cx, cy in (
        (tick + 3, tick + 3),
        (size - tick - 3, tick + 3),
        (tick + 3, size - tick - 3),
        (size - tick - 3, size - tick - 3),
    ):
        ctx.set_line_width(1.0)
        draw_diamond(ctx, cx, cy, 2.4)
        ctx.stroke()

    surface.write_to_png(path)
    print("wrote", os.path.relpath(path, ROOT), f"({size}x{size}, slice {slice_px})")


def grain(path, size=128, seed=0x5EED, strength=20):
    rng = random.Random(seed)
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surface)
    ctx.set_source_rgba(0, 0, 0, 0)
    ctx.paint()
    for _ in range(size * size // 3):
        x = rng.randrange(size)
        y = rng.randrange(size)
        alpha = rng.random() * strength / 255
        shade = 1.0 if rng.random() > 0.45 else 0.0
        ctx.set_source_rgba(shade, shade, shade, alpha)
        ctx.rectangle(x, y, 1, 1)
        ctx.fill()
    surface.write_to_png(path)
    print("wrote", os.path.relpath(path, ROOT))


def sigil_path(ctx, cx, cy, radius, ring=True):
    """A jellyfish dome over a keyhole, ringed like a wax seal."""
    if ring:
        ctx.set_line_width(radius * 0.045)
        ctx.arc(cx, cy, radius * 0.98, 0, math.tau)
        ctx.stroke()
        ctx.set_line_width(radius * 0.018)
        ctx.arc(cx, cy, radius * 0.87, 0, math.tau)
        ctx.stroke()

    # Dome.
    dome_r = radius * 0.52
    ctx.set_line_width(radius * 0.075)
    ctx.new_sub_path()
    ctx.arc(cx, cy - radius * 0.05, dome_r, math.pi, math.tau)
    ctx.stroke()

    # Tentacles.
    ctx.set_line_width(radius * 0.05)
    for index, offset in enumerate((-0.30, -0.10, 0.10, 0.30)):
        x = cx + offset * radius
        sway = radius * (0.05 if index % 2 == 0 else -0.05)
        ctx.new_sub_path()
        ctx.move_to(x, cy - radius * 0.05 + radius * 0.42)
        ctx.curve_to(
            x + sway,
            cy + radius * 0.10,
            x - sway,
            cy + radius * 0.24,
            x + sway * 0.6,
            cy + radius * 0.40,
        )
        ctx.stroke()

    # Keyhole in the dome.
    key_r = radius * 0.11
    ctx.set_line_width(radius * 0.055)
    ctx.arc(cx, cy - radius * 0.12, key_r, 0, math.tau)
    ctx.stroke()
    ctx.new_sub_path()
    ctx.move_to(cx - key_r * 0.45, cy - radius * 0.10)
    ctx.line_to(cx, cy + radius * 0.06)
    ctx.line_to(cx + key_r * 0.45, cy - radius * 0.10)
    ctx.stroke()

    # Sunburst rays between the two rings.
    ctx.set_line_width(radius * 0.012)
    for step in range(24):
        angle = step * math.tau / 24
        x0 = cx + math.cos(angle) * radius * 0.885
        y0 = cy + math.sin(angle) * radius * 0.885
        x1 = cx + math.cos(angle) * radius * 0.965
        y1 = cy + math.sin(angle) * radius * 0.965
        ctx.new_sub_path()
        ctx.move_to(x0, y0)
        ctx.line_to(x1, y1)
        ctx.stroke()


def sigil(path, size=512, brass="#c9a45c"):
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surface)
    r, g, b = hex_rgb(brass)
    ctx.set_source_rgba(r, g, b, 1.0)
    sigil_path(ctx, size / 2, size / 2, size * 0.44)
    surface.write_to_png(path)
    print("wrote", os.path.relpath(path, ROOT))


def icon(path, size=512):
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surface)
    ink = hex_rgb("#07090b")
    base = hex_rgb("#0f1b1e")
    brass = hex_rgb("#c9a45c")
    glow = hex_rgb("#e7c08a")

    # Rounded tile.
    radius = size * 0.19
    ctx.new_sub_path()
    ctx.arc(radius, radius, radius, math.pi, 1.5 * math.pi)
    ctx.arc(size - radius, radius, radius, 1.5 * math.pi, math.tau)
    ctx.arc(size - radius, size - radius, radius, 0, 0.5 * math.pi)
    ctx.arc(radius, size - radius, radius, 0.5 * math.pi, math.pi)
    ctx.close_path()
    gradient = cairo.RadialGradient(
        size * 0.5, size * 0.18, size * 0.05, size * 0.5, size * 0.5, size * 0.8
    )
    gradient.add_color_stop_rgb(0, *base)
    gradient.add_color_stop_rgb(1, *ink)
    ctx.set_source(gradient)
    ctx.fill()
    ctx.clip()

    # Sunburst rays.
    ctx.set_source_rgba(*brass, 0.30)
    ctx.set_line_width(size * 0.006)
    for step in range(48):
        angle = step * math.tau / 48
        x0 = size / 2 + math.cos(angle) * size * 0.16
        y0 = size * 0.46 + math.sin(angle) * size * 0.16
        x1 = size / 2 + math.cos(angle) * size * 0.75
        y1 = size * 0.46 + math.sin(angle) * size * 0.75
        ctx.new_sub_path()
        ctx.move_to(x0, y0)
        ctx.line_to(x1, y1)
        ctx.stroke()

    # Sigil with a warm glow.
    ctx.set_source_rgba(*glow, 0.16)
    ctx.arc(size / 2, size * 0.47, size * 0.38, 0, math.tau)
    ctx.fill()
    ctx.set_source_rgba(*brass, 1.0)
    sigil_path(ctx, size / 2, size * 0.47, size * 0.36)

    surface.write_to_png(path)
    print("wrote", os.path.relpath(path, ROOT))


def main():
    os.makedirs(GALA_UI, exist_ok=True)
    os.makedirs(PACKAGING, exist_ok=True)

    frame(os.path.join(GALA_UI, "frame-dark.png"), "#c9a45c")
    frame(os.path.join(GALA_UI, "frame-light.png"), "#8a6a2f", inner_alpha=0.5)
    grain(os.path.join(GALA_UI, "grain.png"))
    sigil(os.path.join(GALA_UI, "sigil.png"))
    sigil(os.path.join(GALA_UI, "sigil-light.png"), brass="#8a6a2f")
    icon(os.path.join(PACKAGING, "jellygala.png"))


if __name__ == "__main__":
    main()
