# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check a visible synthetic Bot, its text draft and a short single-line message.

Temporarily change an emulator's default text scale, restore it even on failure,
then check that a new process opens the main conversation. No messages are sent.
"""

import argparse
import time
from pathlib import Path

from android_conversation import Device, PACKAGE, bounds, home, named


def exercise(device, bot, message, draft):
    def text_height(nodes):
        if not named(nodes, bot) or (named(nodes, "composer") or {}).get("text") != draft:
            return 0
        for node in nodes:
            if node["class"] == "android.widget.TextView" and node.get("text") == message:
                _, top, _, bottom = bounds(node)
                return bottom - top
        return 0

    def scale(value):
        if value == "null":
            device.adb("shell", "settings", "delete", "system", "font_scale")
        else:
            device.adb("shell", "settings", "put", "system", "font_scale", value)

    original = device.adb("shell", "settings", "get", "system", "font_scale").decode().strip()
    if original not in ("1", "1.0", "null"):
        raise RuntimeError("Start with the emulator's default text size")
    normal = text_height(device.wait("Bot message and text draft", text_height))
    device.capture("01-original")
    try:
        device.adb("shell", "input", "keyevent", "KEYCODE_HOME")
        time.sleep(0.6)
        scale("1.5")
        time.sleep(0.9)
        device.launch()
        larger = device.wait("resized message and draft", lambda nodes: text_height(nodes) > normal)
        print("Text height in pixels", normal, text_height(larger), flush=True)
        device.capture("02-larger")
    finally:
        scale(original)
    device.wait("original message size and draft", lambda nodes: text_height(nodes) == normal)
    device.capture("03-restored")
    device.adb("shell", "am", "force-stop", PACKAGE)
    device.launch()
    device.wait("main conversation on cold launch", home)
    device.capture("04-main")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--bot", required=True)
    parser.add_argument("--message", required=True)
    parser.add_argument("--draft", required=True)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.bot, args.message, args.draft)
