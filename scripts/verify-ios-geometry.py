#!/usr/bin/env python3
"""Reconcile measured UIKit and WebKit sizes with the actual simulator screenshot."""

import argparse
import json
import struct
from pathlib import Path


def require(condition, description):
    if not condition:
        raise SystemExit(description)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("geometry", type=Path)
parser.add_argument("screenshot", type=Path)
parser.add_argument("expected", choices=("compatibility", "portrait", "landscape"))
args = parser.parse_args()
geometry = json.loads(args.geometry.read_text())
with args.screenshot.open("rb") as stream:
    header = stream.read(24)
require(header[:16] == b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR", "invalid screenshot PNG")
pixels = sorted(struct.unpack_from(">II", header, 16))
width, height = geometry["window"]
scale = geometry["scale"]
rendered = sorted((width * scale, height * scale))
print(json.dumps({"screenshotPixels": pixels, "windowPixels": rendered, **geometry}, sort_keys=True))

if args.expected == "compatibility":
    require(rendered[1] < pixels[1] * 0.92, "control without launch screen did not reproduce letterboxing")
else:
    require(geometry["orientation"] == args.expected, "unexpected interface orientation")
    require((width > height) == (args.expected == "landscape"), "window did not rotate")
    require(all(abs(actual - physical) <= 8 for actual, physical in zip(rendered, pixels)),
            "native window does not fill the screenshot")
    x, y, web_width, web_height = geometry["webView"]
    top, left, bottom, right = geometry["safeArea"]
    require(x >= -2 and y >= -2 and x + web_width <= width + 2 and y + web_height <= height + 2,
            "WebView extends outside the window")
    require(web_width >= width - left - right - 8 and web_height >= height - top - bottom - 112,
            "WebView has an unexpected gap inside the safe-area layout")
    viewport = geometry["viewport"]
    require(abs(viewport["width"] - web_width) <= max(left + right + 4, 8),
            "CSS viewport width differs from the native WebView")
    require(abs(viewport["height"] - web_height) <= max(top + bottom + 4, 8),
            "CSS viewport height differs from the native WebView")
    require(viewport["documentWidth"] <= viewport["width"] + 2, "page has horizontal overflow")
    require(viewport["documentHeight"] > viewport["height"], "expected a scrollable management page")
    if args.expected == "landscape":
        require("Accessibility" in geometry["dynamicType"], "accessibility content size was not applied")
