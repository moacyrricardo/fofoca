#!/usr/bin/env python3
"""Build activity-mock.html from mock.src.html: inline the app's real images as data: URIs.

Run from anywhere: python3 specs/030-assets/build.py
The source keeps __MASCOT__ / __LAUNCH__ / __SUMMARY__ / __TRANSCRIPTION__ placeholders so it stays
small and editable; the built file is self-contained (no network, works as file:// or an artifact).
"""
import base64
from pathlib import Path

HERE = Path(__file__).resolve().parent
ASSETS = HERE.parent.parent / "app" / "src" / "assets"
IMAGES = [
    ("MASCOT", "mascot.jpg", "image/jpeg"),
    ("LAUNCH", "launch.png", "image/png"),
    ("SUMMARY", "summary.png", "image/png"),
    ("TRANSCRIPTION", "transcription.png", "image/png"),
]

src = (HERE / "mock.src.html").read_text()
for key, name, mime in IMAGES:
    data = base64.b64encode((ASSETS / name).read_bytes()).decode()
    src = src.replace(f"__{key}__", f"data:{mime};base64,{data}")
(HERE / "activity-mock.html").write_text(src)
print(f"wrote {HERE / 'activity-mock.html'}")
