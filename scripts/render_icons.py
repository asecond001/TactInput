#!/usr/bin/env python3
"""
Deterministic high-craft icon renderer for TactInput (Windows + macOS/iOS).

Generates:
  - assets/icons/tactinput-1024.png   (1024x1024 master brand icon)
  - assets/icons/tactinput-64.png     (64x64 crisp UI header icon)
  - assets/icons/tactinput.ico        (multi-size ICO: 16, 20, 24, 32, 48, 64, 256)
  - assets/icons/mode_zh_light.ico    ("中" dark ink for Windows Light taskbar: 16, 20, 24, 32, 48)
  - assets/icons/mode_en_light.ico    ("英" dark ink for Windows Light taskbar: 16, 20, 24, 32, 48)
  - assets/icons/mode_zh_dark.ico     ("中" crisp light ink for Windows Dark taskbar: 16, 20, 24, 32, 48)
  - assets/icons/mode_en_dark.ico     ("英" crisp light ink for Windows Dark taskbar: 16, 20, 24, 32, 48)
  - apps/ios/TactInputApp/Assets.xcassets/AppIcon.appiconset/AppIcon.png (unified 1024x1024)
  - assets/icons/preview_sheet.png    (contact sheet for visual verification)
"""

from __future__ import annotations

import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont


REPO_ROOT = Path(__file__).resolve().parent.parent
ICONS_DIR = REPO_ROOT / "assets" / "icons"
IOS_APPICON = (
    REPO_ROOT
    / "apps"
    / "ios"
    / "TactInputApp"
    / "Assets.xcassets"
    / "AppIcon.appiconset"
    / "AppIcon.png"
)


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def lerp_rgb(c1: tuple[int, int, int], c2: tuple[int, int, int], t: float) -> tuple[int, int, int]:
    return (
        int(round(lerp(c1[0], c2[0], t))),
        int(round(lerp(c1[1], c2[1], t))),
        int(round(lerp(c1[2], c2[2], t))),
    )


def build_diagonal_gradient(size: int) -> Image.Image:
    """Rich midnight-indigo (#111936) -> cobalt (#1D4ED8) -> luminous sky-blue (#0EA5E9)."""
    c_top_left = (17, 25, 54)
    c_mid = (29, 78, 216)
    c_bot_right = (14, 165, 233)
    img = Image.new("RGBA", (size, size))
    px = img.load()
    denom = max(1, 2 * (size - 1))
    for y in range(size):
        for x in range(size):
            t = (x + y) / denom
            if t < 0.58:
                u = t / 0.58
                r, g, b = lerp_rgb(c_top_left, c_mid, u)
            else:
                u = (t - 0.58) / 0.42
                r, g, b = lerp_rgb(c_mid, c_bot_right, u)
            # Subtle radial spotlight around upper-center keycap
            dx = (x - size * 0.45) / (size * 0.55)
            dy = (y - size * 0.35) / (size * 0.55)
            glow = max(0.0, 1.0 - (dx * dx + dy * dy)) * 0.14
            r = min(255, int(r + 48 * glow))
            g = min(255, int(g + 76 * glow))
            b = min(255, int(b + 110 * glow))
            px[x, y] = (r, g, b, 255)
    return img


def render_brand_icon(target_size: int, full_bleed: bool = False) -> Image.Image:
    """Render the Tactile Ceramic Keycap 'T' monogram at 4x supersampling."""
    ss = 4 if target_size <= 256 else 2
    s = target_size * ss
    canvas = Image.new("RGBA", (s, s), (0, 0, 0, 0))

    if full_bleed:
        pad = 0
        radius = 0
    else:
        pad = int(round(s * (0.04 if target_size <= 32 else 0.055)))
        radius = int(round((s - 2 * pad) * 0.23))

    # Background squircle / tile
    grad = build_diagonal_gradient(s)
    if full_bleed:
        canvas.alpha_composite(grad)
    else:
        mask = Image.new("L", (s, s), 0)
        md = ImageDraw.Draw(mask)
        md.rounded_rectangle([pad, pad, s - pad - 1, s - pad - 1], radius=radius, fill=255)
        tile = Image.new("RGBA", (s, s), (0, 0, 0, 0))
        tile.paste(grad, (0, 0), mask)

        # Crisp top-edge rim highlight for physical depth
        rim = Image.new("RGBA", (s, s), (0, 0, 0, 0))
        rd = ImageDraw.Draw(rim)
        stroke_w = max(ss, int(round(s * 0.012)))
        rd.rounded_rectangle(
            [pad + stroke_w // 2, pad + stroke_w // 2, s - pad - 1 - stroke_w // 2, s - pad - 1 - stroke_w // 2],
            radius=max(1, radius - stroke_w // 2),
            outline=(191, 219, 254, 72),
            width=stroke_w,
        )
        tile.alpha_composite(rim)
        canvas.alpha_composite(tile)

    # Outer sculpted tactile keycap silhouette inside tile
    inner = s - 2 * pad
    if target_size <= 24:
        # Simplified high-contrast geometry for 16px-24px taskbar/tray icons
        # Crisp "T" tactile keybar + stem + cyan tactile indicator dot
        d = ImageDraw.Draw(canvas)
        top_x0 = int(round(pad + inner * 0.19))
        top_x1 = int(round(pad + inner * 0.81))
        top_y0 = int(round(pad + inner * 0.22))
        top_y1 = int(round(pad + inner * 0.43))
        stem_x0 = int(round(pad + inner * 0.39))
        stem_x1 = int(round(pad + inner * 0.61))
        stem_y0 = int(round(pad + inner * 0.41))
        stem_y1 = int(round(pad + inner * 0.78))
        r_sm = max(ss, int(round(inner * 0.07)))

        # Drop shadow
        sh = int(round(inner * 0.04))
        d.rounded_rectangle([top_x0, top_y0 + sh, top_x1, top_y1 + sh], radius=r_sm, fill=(10, 18, 42, 130))
        d.rounded_rectangle([stem_x0, stem_y0 + sh, stem_x1, stem_y1 + sh], radius=r_sm, fill=(10, 18, 42, 130))

        # Porcelain ivory T
        d.rounded_rectangle([top_x0, top_y0, top_x1, top_y1], radius=r_sm, fill=(248, 250, 252, 255))
        d.rounded_rectangle([stem_x0, stem_y0, stem_x1, stem_y1], radius=r_sm, fill=(241, 245, 249, 255))

        # Glowing cyan-teal tactile accent bar below stem
        acc_x0 = int(round(pad + inner * 0.31))
        acc_x1 = int(round(pad + inner * 0.69))
        acc_y0 = int(round(pad + inner * 0.83))
        acc_y1 = int(round(pad + inner * 0.90))
        d.rounded_rectangle([acc_x0, acc_y0, acc_x1, acc_y1], radius=max(1, (acc_y1 - acc_y0) // 2), fill=(45, 212, 191, 255))
    else:
        # Full sculpted tactile keycap base + T-monogram + glowing cyan accent
        key_pad = int(round(inner * 0.145))
        kx0 = pad + key_pad
        ky0 = pad + int(round(inner * 0.13))
        kx1 = s - pad - key_pad
        ky1 = s - pad - int(round(inner * 0.16))
        kr = int(round((kx1 - kx0) * 0.21))

        # Soft shadow beneath keycap
        shadow = Image.new("RGBA", (s, s), (0, 0, 0, 0))
        sd = ImageDraw.Draw(shadow)
        sd.rounded_rectangle(
            [kx0, ky0 + int(s * 0.045), kx1, ky1 + int(s * 0.045)],
            radius=kr,
            fill=(7, 13, 33, 145),
        )
        shadow = shadow.filter(ImageFilter.GaussianBlur(radius=max(1, s * 0.025)))
        canvas.alpha_composite(shadow)

        # Keycap lower skirt (3D tactile depth)
        skirt_h = max(ss, int(round(inner * 0.055)))
        d = ImageDraw.Draw(canvas)
        d.rounded_rectangle(
            [kx0, ky0 + skirt_h, kx1, ky1 + skirt_h],
            radius=kr,
            fill=(199, 214, 238, 255),
        )

        # Keycap top face (porcelain ivory ceramic)
        d.rounded_rectangle(
            [kx0, ky0, kx1, ky1],
            radius=kr,
            fill=(248, 250, 252, 255),
        )

        # Dish bevel inside keycap
        inset = int(round((kx1 - kx0) * 0.065))
        d.rounded_rectangle(
            [kx0 + inset, ky0 + inset, kx1 - inset, ky1 - inset],
            radius=max(1, kr - inset),
            fill=(238, 243, 251, 255),
            outline=(255, 255, 255, 230),
            width=max(1, ss // 2),
        )

        # Bold geometric indigo "T" legend engraved inside keycap dish
        cx = (kx0 + kx1) / 2
        kw = kx1 - kx0
        kh = ky1 - ky0
        bar_w = kw * 0.56
        bar_h = kh * 0.165
        stem_w = kw * 0.205
        stem_h = kh * 0.45
        bar_y0 = ky0 + kh * 0.225
        bar_r = max(ss, int(round(bar_h * 0.24)))

        indigo_dark = (23, 37, 84, 255)
        indigo_mid = (37, 99, 235, 255)
        # Draw stem first, then crossbar, then a clean subtle diagonal keycap notch
        d.rounded_rectangle(
            [int(cx - stem_w / 2), int(bar_y0 + bar_h * 0.45), int(cx + stem_w / 2), int(bar_y0 + bar_h * 0.45 + stem_h)],
            radius=bar_r,
            fill=indigo_mid,
        )
        d.rounded_rectangle(
            [int(cx - bar_w / 2), int(bar_y0), int(cx + bar_w / 2), int(bar_y0 + bar_h)],
            radius=bar_r,
            fill=indigo_dark,
        )
        # Sleek diagonal slash accent on the T junction (echos brand concept)
        slash_w = max(ss * 2, int(round(kw * 0.042)))
        d.line(
            [
                (int(cx - stem_w * 0.62), int(bar_y0 + bar_h * 1.15)),
                (int(cx + stem_w * 0.35), int(bar_y0 - bar_h * 0.15)),
            ],
            fill=(238, 243, 251, 255),
            width=slash_w,
        )

        # Glowing cyan-teal tactile pulse indicator at bottom of keycap
        led_w = kw * 0.26
        led_h = max(ss * 2, kh * 0.065)
        led_y0 = ky1 - kh * 0.145
        d.rounded_rectangle(
            [int(cx - led_w / 2), int(led_y0), int(cx + led_w / 2), int(led_y0 + led_h)],
            radius=max(1, int(led_h // 2)),
            fill=(20, 184, 166, 255),
        )

    return canvas.resize((target_size, target_size), Image.Resampling.LANCZOS)


def find_cjk_font(size: int) -> ImageFont.FreeTypeFont:
    candidates = [
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ]
    for path in candidates:
        if Path(path).is_file():
            return ImageFont.truetype(path, size=size)
    return ImageFont.load_default()


def render_mode_icon(glyph: str, light_taskbar: bool, target_size: int) -> Image.Image:
    """
    Render crisp Windows 11 taskbar-style IME mode glyph ("中" / "英").
    light_taskbar=True  -> dark charcoal ink (#181C24) for light taskbar
    light_taskbar=False -> bright white ink (#F8FAFC) for dark taskbar
    """
    ss = 4
    s = target_size * ss
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)

    ink = (20, 24, 31, 255) if light_taskbar else (248, 250, 252, 255)
    # Render a crisp, unobstructed Windows 11 taskbar glyph ("中" / "英") centered cleanly,
    # matching the clean transparent-background Windows 11 IME indicator in WeChat IME.
    font_size = int(round(s * 0.84))
    font = find_cjk_font(font_size)

    bbox = d.textbbox((0, 0), glyph, font=font)
    tw = bbox[2] - bbox[0]
    th = bbox[3] - bbox[1]
    tx = (s - tw) / 2.0 - bbox[0]
    ty = (s - th) / 2.0 - bbox[1]
    d.text((tx, ty), glyph, font=font, fill=ink)

    out = img.resize((target_size, target_size), Image.Resampling.LANCZOS)
    return out


def _encode_ico_bmp_dib_32(img: Image.Image) -> bytes:
    """Encode an RGBA image as an uncompressed 32bpp BITMAPINFOHEADER + BGRA XOR + 1bpp AND mask."""
    import struct

    rgba = img.convert("RGBA")
    w, h = rgba.size
    px = rgba.tobytes()

    # Bottom-up BGRA pixel array
    xor_rows = bytearray(w * h * 4)
    stride_and = ((w + 31) // 32) * 4
    and_mask = bytearray(stride_and * h)

    for y in range(h):
        src_row = h - 1 - y
        for x in range(w):
            si = (src_row * w + x) * 4
            di = (y * w + x) * 4
            r, g, b, a = px[si], px[si + 1], px[si + 2], px[si + 3]
            xor_rows[di] = b
            xor_rows[di + 1] = g
            xor_rows[di + 2] = r
            xor_rows[di + 3] = a
            if a == 0:
                and_mask[y * stride_and + (x // 8)] |= 0x80 >> (x % 8)

    # BITMAPINFOHEADER (40 bytes): biHeight = 2 * h (XOR + AND masks)
    bih = struct.pack(
        "<IIIHHIIIIII",
        40,
        w,
        h * 2,
        1,
        32,
        0,
        len(xor_rows) + len(and_mask),
        0,
        0,
        0,
        0,
    )
    return bih + bytes(xor_rows) + bytes(and_mask)


def save_multi_ico(frames: list[Image.Image], out_path: Path) -> None:
    """Save a Windows-10/11-compatible multi-resolution ICO:
    32bpp uncompressed BMP DIB for <= 48px (universal Win32/InputIndicator/ExtractIconExW)
    and PNG for >= 64px."""
    import io
    import struct

    out_path.parent.mkdir(parents=True, exist_ok=True)
    ordered = sorted(frames, key=lambda im: im.width)

    payloads: list[tuple[int, int, bytes]] = []
    for im in ordered:
        rgba = im.convert("RGBA")
        if rgba.width <= 48 and rgba.height <= 48:
            data = _encode_ico_bmp_dib_32(rgba)
        else:
            buf = io.BytesIO()
            rgba.save(buf, format="PNG")
            data = buf.getvalue()
        payloads.append((rgba.width, rgba.height, data))

    count = len(payloads)
    header = struct.pack("<HHH", 0, 1, count)
    offset = 6 + count * 16
    dir_entries = bytearray()
    for w, h, data in payloads:
        bw = 0 if w >= 256 else w
        bh = 0 if h >= 256 else h
        dir_entries.extend(struct.pack("<BBBBHHII", bw, bh, 0, 0, 1, 32, len(data), offset))
        offset += len(data)

    with out_path.open("wb") as f:
        f.write(header)
        f.write(dir_entries)
        for _, _, data in payloads:
            f.write(data)


def main() -> None:
    ICONS_DIR.mkdir(parents=True, exist_ok=True)

    # 1. Master 1024x1024 + iOS AppIcon + 64x64 UI header icon
    master_1024 = render_brand_icon(1024, full_bleed=False)
    master_1024.save(ICONS_DIR / "tactinput-1024.png", format="PNG")
    if IOS_APPICON.parent.exists():
        ios_1024 = render_brand_icon(1024, full_bleed=True).convert("RGB")
        ios_1024.save(IOS_APPICON, format="PNG")

    ui_64 = render_brand_icon(64, full_bleed=False)
    ui_64.save(ICONS_DIR / "tactinput-64.png", format="PNG")

    # 2. Windows multi-resolution app icon (.ico)
    app_sizes = [16, 20, 24, 32, 48, 64, 96, 128, 256]
    app_frames = [render_brand_icon(sz, full_bleed=False) for sz in app_sizes]
    save_multi_ico(app_frames, ICONS_DIR / "tactinput.ico")

    # 3. Windows taskbar IME mode icons ("中" / "英" for Light & Dark taskbars)
    mode_sizes = [16, 20, 24, 32, 48]
    mode_specs = [
        ("mode_zh_light.ico", "中", True),
        ("mode_en_light.ico", "英", True),
        ("mode_zh_dark.ico", "中", False),
        ("mode_en_dark.ico", "英", False),
    ]
    for filename, glyph, light_tb in mode_specs:
        frames = [render_mode_icon(glyph, light_tb, sz) for sz in mode_sizes]
        save_multi_ico(frames, ICONS_DIR / filename)

    # 4. Visual verification contact sheet (zoomed 16/24/32/64 + light/dark mode previews)
    sheet = Image.new("RGBA", (880, 320), (244, 246, 250, 255))
    sd = ImageDraw.Draw(sheet)
    # Dark taskbar strip on right half
    sd.rectangle([440, 0, 880, 320], fill=(24, 28, 38, 255))
    # App icon previews (128, 64, 32, 16)
    p128 = render_brand_icon(128)
    sheet.alpha_composite(p128, (32, 32))
    sheet.alpha_composite(render_brand_icon(64), (184, 64))
    sheet.alpha_composite(render_brand_icon(32), (272, 80))
    sheet.alpha_composite(render_brand_icon(16), (324, 88))
    # Light taskbar dual-icon simulation (App + 中 / 英)
    sheet.alpha_composite(render_brand_icon(24), (48, 212))
    sheet.alpha_composite(render_mode_icon("中", True, 24), (84, 212))
    sheet.alpha_composite(render_brand_icon(24), (160, 212))
    sheet.alpha_composite(render_mode_icon("英", True, 24), (196, 212))
    # Zoomed 64x64 mode light
    sheet.alpha_composite(render_mode_icon("中", True, 48), (272, 200))
    sheet.alpha_composite(render_mode_icon("英", True, 48), (336, 200))

    # Dark taskbar previews
    sheet.alpha_composite(render_brand_icon(128), (472, 32))
    sheet.alpha_composite(render_brand_icon(64), (624, 64))
    sheet.alpha_composite(render_brand_icon(24), (488, 212))
    sheet.alpha_composite(render_mode_icon("中", False, 24), (524, 212))
    sheet.alpha_composite(render_brand_icon(24), (600, 212))
    sheet.alpha_composite(render_mode_icon("英", False, 24), (636, 212))
    sheet.alpha_composite(render_mode_icon("中", False, 48), (712, 200))
    sheet.alpha_composite(render_mode_icon("英", False, 48), (776, 200))

    sheet.save(ICONS_DIR / "preview_sheet.png", format="PNG")
    print(f"Generated icons in {ICONS_DIR}")


if __name__ == "__main__":
    main()
