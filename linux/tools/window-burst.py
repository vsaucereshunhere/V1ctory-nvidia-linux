"""Capture consecutive frames from an X11 window: window-burst.py WINDOW OUTDIR."""

import argparse
import csv
import ctypes as c
from ctypes.util import find_library
from pathlib import Path
import time

from PIL import Image


class XImage(c.Structure):
    _fields_ = [
        ("width", c.c_int), ("height", c.c_int), ("xoffset", c.c_int),
        ("format", c.c_int), ("data", c.c_void_p), ("byte_order", c.c_int),
        ("bitmap_unit", c.c_int), ("bitmap_bit_order", c.c_int),
        ("bitmap_pad", c.c_int), ("depth", c.c_int), ("stride", c.c_int),
        ("bits_per_pixel", c.c_int),
        ("red_mask", c.c_ulong), ("green_mask", c.c_ulong), ("blue_mask", c.c_ulong),
    ]


def capture(window, count, interval):
    x11 = c.CDLL(find_library("X11") or "libX11.so.6")
    x11.XOpenDisplay.argtypes = [c.c_char_p]
    x11.XOpenDisplay.restype = c.c_void_p
    x11.XCloseDisplay.argtypes = [c.c_void_p]
    x11.XGetGeometry.argtypes = [c.c_void_p, c.c_ulong, c.POINTER(c.c_ulong),
                                *([c.POINTER(c.c_int)] * 2), *([c.POINTER(c.c_uint)] * 4)]
    x11.XGetImage.argtypes = [c.c_void_p, c.c_ulong, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_ulong, c.c_int]
    x11.XGetImage.restype = c.POINTER(XImage)
    x11.XDestroyImage.argtypes = [c.POINTER(XImage)]
    display = x11.XOpenDisplay(None)
    if not display:
        raise OSError("Cannot open the X11 display")
    frames = []
    try:
        root, x, y = c.c_ulong(), c.c_int(), c.c_int()
        w, h, border, depth = (c.c_uint() for _ in range(4))
        if not x11.XGetGeometry(display, window, *(c.byref(v) for v in (root, x, y, w, h, border, depth))):
            raise OSError("Cannot get window geometry")
        start = time.monotonic()
        for i in range(count):
            time.sleep(max(0, start + i * interval - time.monotonic()))
            stamp = time.monotonic() - start
            utc_before = time.time_ns()
            image = x11.XGetImage(display, window, 0, 0, w.value, h.value, c.c_ulong(-1).value, 2)
            utc_after = time.time_ns()
            if not image:
                raise OSError("Cannot read the window image")
            try:
                view = image.contents
                layout = view.byte_order, view.bits_per_pixel, view.red_mask, view.green_mask, view.blue_mask
                if layout != (0, 32, 0xff0000, 0xff00, 0xff):
                    raise OSError(f"Unsupported X11 pixel layout: {layout!r}")
                data = c.string_at(view.data, view.stride * view.height)
                frames.append((stamp, utc_before, utc_after,
                               Image.frombytes("RGB", (view.width, view.height),
                                               data, "raw", "BGRX", view.stride, 1)))
            finally:
                x11.XDestroyImage(image)
    finally:
        x11.XCloseDisplay(display)
    return frames


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("window", type=lambda value: int(value, 0))
    parser.add_argument("outdir", type=Path)
    parser.add_argument("--count", type=int, default=10)
    parser.add_argument("--interval", type=float, default=0.2)
    args = parser.parse_args()
    if not 1 <= args.count <= 60 or not 0 < args.interval <= 5:
        parser.error("Expected 1–60 frames and an interval greater than 0 and at most 5 seconds")
    frames = capture(args.window, args.count, args.interval)
    args.outdir.mkdir(parents=True, exist_ok=True)
    with (args.outdir / "timestamps.csv").open("w", newline="") as output:
        rows = csv.writer(output)
        rows.writerow(("file", "capture_start_unix_ns", "capture_end_unix_ns"))
        for i, (stamp, utc_before, utc_after, frame) in enumerate(frames, 1):
            name = f"{i:02d}-{stamp:.3f}s.png"
            frame.save(args.outdir / name, compress_level=1)
            rows.writerow((name, utc_before, utc_after))


if __name__ == "__main__":
    main()
