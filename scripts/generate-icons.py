#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""
Deterministic cross-platform icon generator for O-Machine, Homie and Roamie.

Single source of truth:
  docs/assets/o-machine-master.png  (1024x1024 lossless S2 capybara-with-apple master)

Usage:
  uv run --with pillow --with numpy python3 scripts/generate-icons.py
  uv run --with pillow --with numpy python3 scripts/generate-icons.py --check
  uv run --with pillow --with numpy python3 scripts/generate-icons.py --roamie
  uv run --with pillow --with numpy python3 scripts/generate-icons.py --roamie --check
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter

REPO_ROOT = Path(__file__).resolve().parent.parent
MASTER_PATH = REPO_ROOT / "docs" / "assets" / "o-machine-master.png"

# Output targets grouped by consumer
DOCS_ICON_PATH = REPO_ROOT / "docs" / "assets" / "o-machine-icon.png"
HOMIE_ICONS_DIR = REPO_ROOT / "apps" / "homie" / "desktop" / "icons"
WEB_PUBLIC_DIR = REPO_ROOT / "apps" / "homie" / "web" / "public"
MOBILE_DIR = REPO_ROOT / "apps" / "roamie" / "mobile"

IVORY_BG = (249, 246, 236)

EXPECTED_PNG_SPECS: list[tuple[Path, tuple[int, int], str]] = [
    (DOCS_ICON_PATH, (256, 256), "RGBA"),
    (HOMIE_ICONS_DIR / "32x32.png", (32, 32), "RGBA"),
    (HOMIE_ICONS_DIR / "128x128.png", (128, 128), "RGBA"),
    (HOMIE_ICONS_DIR / "128x128@2x.png", (256, 256), "RGBA"),
    (HOMIE_ICONS_DIR / "icon.png", (512, 512), "RGBA"),
    (HOMIE_ICONS_DIR / "tray-template.png", (44, 44), "RGBA"),
    (HOMIE_ICONS_DIR / "tray-color.png", (64, 64), "RGBA"),
    (WEB_PUBLIC_DIR / "favicon-32x32.png", (32, 32), "RGBA"),
    (WEB_PUBLIC_DIR / "apple-touch-icon.png", (180, 180), "RGB"),
]


def squircle_mask(size: int, n: float = 5.0) -> Image.Image:
    """High-res anti-aliased Apple continuous squircle (superellipse) alpha mask."""
    ss = 2
    s = size * ss
    yy, xx = np.mgrid[0:s, 0:s].astype(np.float32)
    nx = (xx - (s - 1) / 2.0) / ((s - 2) / 2.0)
    ny = (yy - (s - 1) / 2.0) / ((s - 2) / 2.0)
    val = np.power(np.abs(nx), n) + np.power(np.abs(ny), n)
    edge = np.clip((1.0 - val) * (s * 0.28) + 0.5, 0.0, 1.0)
    mask = Image.fromarray((edge * 255).astype(np.uint8), mode="L")
    return mask.resize((size, size), Image.Resampling.LANCZOS)


def shift_down(src: Image.Image, ratio: float = 0.025) -> Image.Image:
    """Shift subject downward slightly so apple leaf has comfortable top breathing room."""
    shifted = Image.new("RGB", src.size, IVORY_BG)
    shifted.paste(src, (0, int(round(src.height * ratio))))
    return shifted


def build_macos_squircle(src: Image.Image, out_size: int = 1024) -> Image.Image:
    """Apple Big Sur/Sequoia icon grid: 824/1024 superellipse + soft shadow + warm hairline."""
    canvas = Image.new("RGBA", (out_size, out_size), (0, 0, 0, 0))
    inner = int(round(out_size * (824.0 / 1024.0)))
    pad = (out_size - inner) // 2

    tile = shift_down(src, 0.025).resize((inner, inner), Image.Resampling.LANCZOS).convert("RGBA")
    mask = squircle_mask(inner, n=5.0)
    tile.putalpha(mask)

    # Subtle Apple-style drop shadow behind the squircle
    shadow_alpha = mask.point(lambda a: int(a * 0.30))
    shadow = Image.new("RGBA", (out_size, out_size), (0, 0, 0, 0))
    shadow_layer = Image.new("RGBA", (inner, inner), (32, 22, 14, 255))
    shadow_layer.putalpha(shadow_alpha)
    shadow.paste(shadow_layer, (pad, pad + int(out_size * 0.018)))
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=out_size * 0.024))

    canvas = Image.alpha_composite(canvas, shadow)
    canvas.paste(tile, (pad, pad), tile)

    # Subtle warm inner hairline border so the ivory tile stays crisp on light wallpapers
    border_outer = squircle_mask(inner, n=5.0)
    border_inner = squircle_mask(inner - 4, n=5.0)
    ring_arr = np.asarray(border_outer, dtype=np.int16).copy()
    ring_arr[2:-2, 2:-2] = np.clip(
        ring_arr[2:-2, 2:-2] - np.asarray(border_inner, dtype=np.int16), 0, 255
    )
    border_rgba = Image.new("RGBA", (inner, inner), (60, 42, 26, 255))
    border_rgba.putalpha(Image.fromarray((ring_arr * 0.14).astype(np.uint8), mode="L"))
    canvas.alpha_composite(border_rgba, (pad, pad))
    return canvas


def build_desktop_rounded(src: Image.Image, out_size: int = 1024) -> Image.Image:
    """Windows/Linux full-presence rounded icon (94% fill + crisp warm hairline)."""
    canvas = Image.new("RGBA", (out_size, out_size), (0, 0, 0, 0))
    inner = int(round(out_size * 0.94))
    pad = (out_size - inner) // 2

    tile = shift_down(src, 0.025).resize((inner, inner), Image.Resampling.LANCZOS).convert("RGBA")
    mask = squircle_mask(inner, n=5.0)
    tile.putalpha(mask)
    canvas.paste(tile, (pad, pad), tile)

    border_outer = squircle_mask(inner, n=5.0)
    border_inner = squircle_mask(inner - 6, n=5.0)
    ring_arr = np.asarray(border_outer, dtype=np.int16).copy()
    ring_arr[3:-3, 3:-3] = np.clip(
        ring_arr[3:-3, 3:-3] - np.asarray(border_inner, dtype=np.int16), 0, 255
    )
    border_rgba = Image.new("RGBA", (inner, inner), (60, 42, 26, 255))
    border_rgba.putalpha(Image.fromarray((ring_arr * 0.18).astype(np.uint8), mode="L"))
    canvas.alpha_composite(border_rgba, (pad, pad))
    return canvas


def _bilinear_bg_dist(arr: np.ndarray) -> np.ndarray:
    """Per-pixel Euclidean RGB distance from the subtle warm-ivory corner gradient."""
    h, w, _ = arr.shape
    bg_tl = arr[10, 10]
    bg_tr = arr[10, -11]
    bg_br = arr[-11, -11]
    bg_bl = bg_tl + bg_br - bg_tr
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    u = xx / (w - 1)
    v = yy / (h - 1)
    bg = (
        ((1.0 - u) * (1.0 - v))[..., None] * bg_tl
        + (u * (1.0 - v))[..., None] * bg_tr
        + ((1.0 - u) * v)[..., None] * bg_bl
        + (u * v)[..., None] * bg_br
    )
    return np.linalg.norm(arr - bg, axis=2)


def transparent_subject(src: Image.Image, *, clear_below: int, solid_above: int) -> Image.Image:
    """Use distance from the ivory backdrop to preserve antialiased edges."""
    arr = np.asarray(src.convert("RGB"), dtype=np.float32)
    dist = _bilinear_bg_dist(arr)
    alpha = np.clip((dist - clear_below) / (solid_above - clear_below), 0.0, 1.0)
    rgba = np.dstack([arr.astype(np.uint8), (alpha * 255).astype(np.uint8)])
    return Image.fromarray(rgba)


def build_transparent_cutout(subject: Image.Image, out_size: int = 256) -> Image.Image:
    """A tight crop with a round bust for small icons and free-standing marks."""
    crop_x0, crop_y0, crop_s = 158, 76, 764
    cropped = subject.crop(
        (crop_x0, crop_y0, crop_x0 + crop_s, crop_y0 + crop_s)
    )

    cy, cx = np.mgrid[0:crop_s, 0:crop_s].astype(np.float32)
    rad = crop_s * 0.495
    rdist = np.sqrt((cx - crop_s * 0.50) ** 2 + (cy - crop_s * 0.50) ** 2)
    circle_a = np.clip((rad - rdist) * 0.35 + 0.5, 0.0, 1.0)
    blend_y = np.clip((cy - crop_s * 0.44) / (crop_s * 0.12), 0.0, 1.0)
    final_clip = (1.0 - blend_y) + blend_y * circle_a

    cr_arr = np.asarray(cropped, dtype=np.float32)
    cr_arr[:, :, 3] *= final_clip
    out = Image.fromarray(cr_arr.astype(np.uint8), mode="RGBA")

    padded = Image.new("RGBA", (out_size, out_size), (0, 0, 0, 0))
    inner = int(round(out_size * 0.94))
    pad = (out_size - inner) // 2
    padded.paste(out.resize((inner, inner), Image.Resampling.LANCZOS), (pad, pad))
    return padded


def _circular_dilate(
    mask_bool: np.ndarray, blur_r: float, lo: float = 0.20, hi: float = 0.45
) -> np.ndarray:
    """Isotropic smooth circular dilation via GaussianBlur + anti-aliased threshold."""
    im = Image.fromarray((mask_bool.astype(np.uint8) * 255), mode="L")
    blurred = np.asarray(im.filter(ImageFilter.GaussianBlur(radius=blur_r)), dtype=np.float32) / 255.0
    return np.clip((blurred - lo) / max(1e-4, hi - lo), 0.0, 1.0)


def monochrome_subject(src: Image.Image) -> np.ndarray:
    """Keep the apple and face legible when the OS supplies a single tint."""
    arr = np.asarray(src.convert("RGB"), dtype=np.float32)
    h, w, _ = arr.shape
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    dist = _bilinear_bg_dist(arr)
    fg_alpha = np.clip((dist - 15.0) / 18.0, 0.0, 1.0)
    fg = fg_alpha > 0.45

    r_ch, g_ch, b_ch = arr[:, :, 0], arr[:, :, 1], arr[:, :, 2]
    red_apple = fg & (yy < 355) & ((r_ch - g_ch) > 65) & (r_ch > 135)
    green_leaf = fg & (yy < 195) & ((g_ch - r_ch) > 6)
    stem = fg & (yy < 205) & (r_ch < 155) & (g_ch < 125) & (b_ch < 95)

    apple_raw_dil = _circular_dilate(red_apple | green_leaf | stem, blur_r=4.0, lo=0.25, hi=0.55)
    body_alpha = np.clip(fg_alpha * (1.0 - apple_raw_dil), 0.0, 1.0)
    body_alpha[yy < 292] = 0.0

    # Lift apple cleanly so a crisp contour-hugging separation gap remains visible at 22pt
    lift_px = 18
    apple_body_a = np.clip(
        fg_alpha * _circular_dilate(red_apple, blur_r=2.5, lo=0.20, hi=0.50), 0.0, 1.0
    )
    leaf_a = np.clip(
        fg_alpha * _circular_dilate(green_leaf, blur_r=3.0, lo=0.20, hi=0.50), 0.0, 1.0
    )
    stem_a = _circular_dilate(stem, blur_r=5.0, lo=0.18, hi=0.45)
    apple_combined = np.maximum.reduce([apple_body_a, leaf_a, stem_a])

    apple_lifted = np.zeros_like(apple_combined)
    apple_lifted[:-lift_px, :] = apple_combined[lift_px:, :]

    apple_halo = _circular_dilate(apple_lifted > 0.40, blur_r=14.0, lo=0.14, hi=0.26)
    body_alpha = body_alpha * (1.0 - apple_halo)

    # Extract exact S2 dark facial strokes and apply isotropic smoothing so the closed eye,
    # oval nostril, and serene smile stay razor-crisp as knockouts at 44x44px.
    dark_head = fg & (yy > 370) & (yy < 650) & (xx > 480) & (r_ch < 130) & (g_ch < 100)
    eye_mask = dark_head & (xx < 700) & (yy < 480)
    nostril_mask = dark_head & (xx > 760) & (yy < 520)
    mouth_mask = dark_head & (xx > 720) & (yy > 530)

    eye_ko = _circular_dilate(eye_mask, blur_r=6.0, lo=0.20, hi=0.42)
    nostril_ko = _circular_dilate(nostril_mask, blur_r=2.5, lo=0.30, hi=0.55)
    mouth_ko = _circular_dilate(mouth_mask, blur_r=4.5, lo=0.24, hi=0.46)
    all_ko = np.maximum.reduce([eye_ko, nostril_ko, mouth_ko])

    return np.clip(body_alpha * (1.0 - all_ko) + apple_lifted, 0.0, 1.0)


def build_monochrome_cutout(final_alpha: np.ndarray, out_size: int) -> Image.Image:
    """Scale the single-channel template for menu bars, notifications and adaptive icons."""
    crop_x0, crop_y0, crop_s = 164, 58, 764
    cropped_a = final_alpha[crop_y0 : crop_y0 + crop_s, crop_x0 : crop_x0 + crop_s].copy()

    cy, cx = np.mgrid[0:crop_s, 0:crop_s].astype(np.float32)
    rad = crop_s * 0.485
    rdist = np.sqrt((cx - crop_s * 0.50) ** 2 + (cy - crop_s * 0.50) ** 2)
    circle_a = np.clip((rad - rdist) * 0.25 + 0.5, 0.0, 1.0)
    blend_y = np.clip((cy - crop_s * 0.48) / (crop_s * 0.12), 0.0, 1.0)
    cropped_a *= (1.0 - blend_y) + blend_y * circle_a

    # 86% active glyph height inside 44x44px => ~38px (~19pt @2x) matching Apple menu bar weight
    master_sz = 512
    inner = int(round(master_sz * 0.86))
    pad = (master_sz - inner) // 2
    alpha_im = Image.fromarray((np.clip(cropped_a, 0.0, 1.0) * 255).astype(np.uint8), mode="L")
    alpha_pad = Image.new("L", (master_sz, master_sz), 0)
    alpha_pad.paste(alpha_im.resize((inner, inner), Image.Resampling.LANCZOS), (pad, pad))

    alpha_out = alpha_pad.resize((out_size, out_size), Image.Resampling.LANCZOS)
    a_arr = np.asarray(alpha_out, dtype=np.float32) / 255.0
    a_arr = np.clip((a_arr - 0.5) * 1.22 + 0.5, 0.0, 1.0)
    return Image.fromarray((a_arr * 255).astype(np.uint8))


def save_icns(macos_1024: Image.Image, out_path: Path) -> None:
    """Write canonical Apple .icns via native iconutil when available, else Pillow ICNS."""
    iconutil = shutil.which("iconutil")
    if iconutil:
        with tempfile.TemporaryDirectory(prefix="om-iconset-") as tmp:
            iconset = Path(tmp) / "Homie.iconset"
            iconset.mkdir()
            entries = [
                ("icon_16x16.png", 16),
                ("icon_16x16@2x.png", 32),
                ("icon_32x32.png", 32),
                ("icon_32x32@2x.png", 64),
                ("icon_128x128.png", 128),
                ("icon_128x128@2x.png", 256),
                ("icon_256x256.png", 256),
                ("icon_256x256@2x.png", 512),
                ("icon_512x512.png", 512),
                ("icon_512x512@2x.png", 1024),
            ]
            for name, sz in entries:
                resized = (
                    macos_1024
                    if sz == macos_1024.width
                    else macos_1024.resize((sz, sz), Image.Resampling.LANCZOS)
                )
                resized.save(iconset / name, format="PNG", optimize=True)
            subprocess.run(
                [iconutil, "-c", "icns", str(iconset), "-o", str(out_path)],
                check=True,
            )
            return

    macos_1024.save(
        out_path,
        format="ICNS",
        sizes=[(16, 16), (32, 32), (64, 64), (128, 128), (256, 256), (512, 512), (1024, 1024)],
    )


def generate_desktop_and_web() -> None:
    if not MASTER_PATH.is_file():
        raise FileNotFoundError(f"missing brand master: {MASTER_PATH}")

    src = Image.open(MASTER_PATH).convert("RGB")
    if src.size != (1024, 1024):
        raise ValueError(f"expected 1024x1024 master, got {src.size}")

    DOCS_ICON_PATH.parent.mkdir(parents=True, exist_ok=True)
    HOMIE_ICONS_DIR.mkdir(parents=True, exist_ok=True)
    WEB_PUBLIC_DIR.mkdir(parents=True, exist_ok=True)

    macos_1024 = build_macos_squircle(src, 1024)
    desktop_1024 = build_desktop_rounded(src, 1024)
    cutout_256 = build_transparent_cutout(transparent_subject(src, clear_below=14, solid_above=36))
    tray_template_44 = Image.new("RGBA", (44, 44), "black")
    tray_template_44.putalpha(build_monochrome_cutout(monochrome_subject(src), 44))
    apple_touch_180 = shift_down(src, 0.025).resize((180, 180), Image.Resampling.LANCZOS)

    # 1. Brand docs badge
    macos_1024.resize((256, 256), Image.Resampling.LANCZOS).save(
        DOCS_ICON_PATH, format="PNG", optimize=True
    )

    # 2. Homie desktop app icons (.icns, .ico, PNGs, OS tray)
    save_icns(macos_1024, HOMIE_ICONS_DIR / "icon.icns")
    desktop_1024.save(
        HOMIE_ICONS_DIR / "icon.ico",
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )
    for name, sz in [
        ("32x32.png", 32),
        ("128x128.png", 128),
        ("128x128@2x.png", 256),
        ("icon.png", 512),
    ]:
        desktop_1024.resize((sz, sz), Image.Resampling.LANCZOS).save(
            HOMIE_ICONS_DIR / name, format="PNG", optimize=True
        )

    tray_template_44.save(HOMIE_ICONS_DIR / "tray-template.png", format="PNG", optimize=True)
    cutout_256.resize((64, 64), Image.Resampling.LANCZOS).save(
        HOMIE_ICONS_DIR / "tray-color.png", format="PNG", optimize=True
    )

    # 3. Web / Vite favicons
    cutout_256.save(WEB_PUBLIC_DIR / "favicon.ico", format="ICO", sizes=[(16, 16), (32, 32)])
    cutout_256.resize((32, 32), Image.Resampling.LANCZOS).save(
        WEB_PUBLIC_DIR / "favicon-32x32.png", format="PNG", optimize=True
    )
    apple_touch_180.save(WEB_PUBLIC_DIR / "apple-touch-icon.png", format="PNG", optimize=True)


def check_desktop_and_web() -> int:
    errors: list[str] = []
    all_paths: list[Path] = [
        MASTER_PATH,
        HOMIE_ICONS_DIR / "icon.icns",
        HOMIE_ICONS_DIR / "icon.ico",
        WEB_PUBLIC_DIR / "favicon.ico",
        *(p for p, _, _ in EXPECTED_PNG_SPECS),
    ]

    for path in all_paths:
        if not path.is_file() or path.stat().st_size == 0:
            errors.append(f"missing or empty asset: {path.relative_to(REPO_ROOT)}")

    if not errors:
        with Image.open(MASTER_PATH) as im:
            if im.size != (1024, 1024) or im.mode != "RGB":
                errors.append(f"o-machine-master.png: expected 1024x1024 RGB, got {im.size} {im.mode}")

        for path, exp_size, exp_mode in EXPECTED_PNG_SPECS:
            with Image.open(path) as im:
                if im.size != exp_size or im.mode != exp_mode:
                    errors.append(
                        f"{path.relative_to(REPO_ROOT)}: expected {exp_size} {exp_mode}, got {im.size} {im.mode}"
                    )

        # Verify macOS template tray icon has strictly monochrome black RGB
        with Image.open(HOMIE_ICONS_DIR / "tray-template.png") as im:
            arr = np.asarray(im)
            visible = arr[:, :, 3] > 0
            if not np.any(visible):
                errors.append("tray-template.png has zero visible pixels")
            elif np.any(arr[visible][:, :3] != 0):
                errors.append("tray-template.png contains non-black RGB channels")

        if (HOMIE_ICONS_DIR / "icon.icns").read_bytes()[:4] != b"icns":
            errors.append("icon.icns missing 'icns' magic header")
        for ico in (HOMIE_ICONS_DIR / "icon.ico", WEB_PUBLIC_DIR / "favicon.ico"):
            if ico.read_bytes()[:4] != b"\x00\x00\x01\x00":
                errors.append(f"{ico.relative_to(REPO_ROOT)} missing ICO magic header")

    if errors:
        for err in errors:
            print(f"generate-icons: ERROR: {err}", file=sys.stderr)
        return 1

    total_bytes = sum(p.stat().st_size for p in all_paths)
    print(f"generate-icons: OK ({len(all_paths)} assets, {total_bytes / 1024:.1f} KiB total)")
    for p in all_paths:
        print(f"  {p.stat().st_size:8d} B  {p.relative_to(REPO_ROOT)}")
    return 0


def adaptive_layer(mark: Image.Image, extent_dp: float) -> Image.Image:
    """Keep the visible bust inside Android's 66 dp safe circle on a 108 dp layer."""
    layer = Image.new("RGBA", (1024, 1024))
    side = round(layer.width * extent_dp / 108)
    inset = (layer.width - side) // 2
    layer.paste(mark.resize((side, side), Image.Resampling.LANCZOS), (inset, inset))
    y, x = np.nonzero(np.asarray(layer.getchannel("A")))
    center = (layer.width - 1) / 2
    if x.size == 0 or np.hypot(x - center, y - center).max() > layer.width * 33 / 108:
        raise ValueError("Android foreground must be visible and fit inside the 66 dp safe circle")
    return layer


def roamie_icons(src: Image.Image) -> dict[Path, Image.Image]:
    assets = MOBILE_DIR / "assets"
    notifications = MOBILE_DIR / "modules/roamie-native-notifications/android/src/main/res"
    # Large marks reveal the ivory grain at the silhouette edge on dark themes.
    subject = transparent_subject(src, clear_below=56, solid_above=132)
    alpha = monochrome_subject(src)
    # iOS applies its own icon shape. Align all three appearances with
    # Homie's touch icon, including the space above the leaf.
    dark = Image.new("RGBA", src.size)
    tinted = Image.new("RGB", src.size)
    offset = (0, round(src.height * 0.025))
    dark.paste(subject, offset)
    tinted.paste(Image.fromarray((alpha * 255).astype(np.uint8)), offset)

    mark = build_transparent_cutout(subject, 768)
    silhouette = build_monochrome_cutout(alpha, 768)
    white = Image.new("RGBA", silhouette.size, "white")
    white.putalpha(silhouette)
    icons = {
        assets / "icon.png": shift_down(src),
        assets / "icon-dark.png": dark,
        assets / "icon-tinted.png": tinted,
        assets / "capybara.png": mark.resize((512, 512), Image.Resampling.LANCZOS),
        # The template includes more breathing room than the color mark.
        assets / "foreground.png": adaptive_layer(mark, 66),
        assets / "monochrome.png": adaptive_layer(white, 72),
    }
    for density, side in [("mdpi", 24), ("hdpi", 36), ("xhdpi", 48), ("xxhdpi", 72), ("xxxhdpi", 96)]:
        path = notifications / f"drawable-{density}" / "roamie_notification.png"
        icon = Image.new("RGBA", (side, side), "white")
        icon.putalpha(build_monochrome_cutout(alpha, side))
        icons[path] = icon
    return icons


def sync_roamie_icons(*, check_only: bool) -> int:
    with Image.open(MASTER_PATH) as src:
        if src.size != (1024, 1024) or src.mode != "RGB":
            raise ValueError("expected a 1024x1024 RGB brand master")
        icons = roamie_icons(src)
    errors = []
    for path, expected in icons.items():
        if not check_only:
            path.parent.mkdir(exist_ok=True, parents=True)
            expected.save(path, optimize=True)
        if not path.is_file():
            errors.append(path)
            continue
        with Image.open(path) as actual:
            # Compare decoded pixels so PNG encoder differences are harmless.
            if (
                actual.mode != expected.mode
                or actual.size != expected.size
                or actual.tobytes() != expected.tobytes()
            ):
                errors.append(path)
    if errors:
        for path in errors:
            print(f"Missing or stale Roamie icon: {path.relative_to(REPO_ROOT)}", file=sys.stderr)
        return 1
    print(f"generate-icons: OK ({len(icons)} Roamie assets)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate application icons from the shared brand master.")
    parser.add_argument("--roamie", action="store_true", help="Target Roamie alone.")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Validate existing generated icon assets without rewriting files.",
    )
    args = parser.parse_args()
    if args.roamie:
        return sync_roamie_icons(check_only=args.check)
    if not args.check:
        generate_desktop_and_web()
    return check_desktop_and_web()


if __name__ == "__main__":
    raise SystemExit(main())
