# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check a stationary, saturated synthetic photo and its selected thumbnail.

Use a disposable portrait emulator. The test briefly disables all networking.
Open the photo with controls visible before running. Requires adb and ffmpeg.
"""

import argparse
import secrets
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from android_conversation import Device, bounds, enabled, named


def check_frames(recording, region, label):
    # Sample an interior patch. A placeholder and the empty viewer both lose
    # the dominant color of the test image, even for a single recorded frame.
    pixels = subprocess.check_output([
        "ffmpeg", "-nostdin", "-loglevel", "error", "-i", str(recording),
        "-vf", f"crop={region},scale=1:1:flags=area", "-pix_fmt", "rgb24",
        "-fps_mode", "passthrough", "-enc_time_base", "1:1000000", "-f", "rawvideo", "-",
    ], timeout=20)
    if len(pixels) < 6:
        raise RuntimeError("No screen changes recorded")
    dominant = pixels[:3].index(max(pixels[:3]))
    for start in range(0, len(pixels), 3):
        color = pixels[start:start + 3]
        if color[dominant] - sorted(color)[1] < 30:
            raise RuntimeError(f"{label} disappeared in frame {start // 3 + 1}")
    print(f"Verified {label} across {len(pixels) // 3} recorded frames")


def record_reconnect(device, recording):
    def setting(key):
        return device.adb("shell", "settings", "get", "global", key).strip()

    if setting("airplane_mode_on") != b"0" or setting("wifi_on") != b"1":
        raise RuntimeError("Start with airplane mode off and Wi-Fi on")
    remote = f"/sdcard/roamie-{secrets.token_hex(8)}.mp4"
    try:
        with ThreadPoolExecutor(max_workers=1) as recorder:
            video = recorder.submit(device.adb, "shell", "screenrecord", "--time-limit", "13", remote)
            time.sleep(1)
            try:
                device.adb("shell", "cmd", "connectivity", "airplane-mode", "enable")
                device.adb("shell", "svc", "wifi", "disable")
                time.sleep(2)
                if setting("airplane_mode_on") != b"1" or setting("wifi_on") != b"0":
                    raise RuntimeError("The emulator did not go offline")
            finally:
                try:
                    device.adb("shell", "cmd", "connectivity", "airplane-mode", "disable")
                finally:
                    device.adb("shell", "svc", "wifi", "enable")
            video.result()
        if setting("airplane_mode_on") != b"0" or setting("wifi_on") != b"1":
            raise RuntimeError("The emulator did not restore connectivity")
        device.adb("pull", remote, recording)
    finally:
        device.adb("shell", "rm", "-f", remote)


def exercise(device, photo):
    def ready(nodes):
        return ((named(nodes, "photo-viewer") or {}).get("content-desc") == photo
                and enabled(named(nodes, "zoom-photo")))

    ui = device.wait("synthetic photo with controls", ready)
    next_button = named(ui, "Next image", "下一张图片")
    if not next_button:
        raise RuntimeError("Open a photo in a multi-photo album")
    top = bounds(next_button)[1]
    selected = next((node for node in ui
                     if node.get("selected") == "true" and bounds(node)[1] == top), None)
    if not selected:
        raise RuntimeError("The selected thumbnail must be visible")
    left, top, right, bottom = bounds(selected)
    recording = device.artifacts / "reconnect.mp4"
    record_reconnect(device, recording)
    device.wait("original photo after reconnect", ready)
    check_frames(recording, "iw/4:ih/10", "photo")
    edge = (right - left) // 3
    x, y = (left + right - edge) // 2, (top + bottom - edge) // 2
    check_frames(recording, f"{edge}:{edge}:{x}:{y}", "selected thumbnail")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--photo", required=True)
    parser.add_argument("--artifacts", type=Path, required=True)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.photo)
