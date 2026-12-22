# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check a main or Bot conversation with one earlier page of synthetic messages.

Start at the latest message with no keyboard. The anchor is the first visible
message when scrolled to the top of the initial page. No messages are sent.
"""

import argparse
import time
from pathlib import Path

from android_conversation import Device, bounds, enabled, named

EARLIER = ("Load earlier messages", "加载更早的消息")
LATEST = ("Jump to latest", "回到最新消息")


def exercise(device, anchor, latest):
    def at_end(nodes):
        return named(nodes, latest) and not named(nodes, *LATEST) and enabled(named(nodes, "composer"))

    ui = device.wait("latest message", at_end)
    timeline = next(node for node in ui if node["class"] == "android.widget.ScrollView"
                    and node.get("scrollable") == "true")
    left, top, right, bottom = bounds(timeline)
    x = (left + right) // 2
    height = bottom - top
    edge = height // 10
    device.adb("shell", "input", "swipe", x, top + edge, x, top + edge + height // 12, 560)
    device.wait("shallow drag keeps the button hidden", at_end)
    device.capture("01-near")
    for _ in range(24):
        device.adb("shell", "input", "swipe", x, top + edge, x, bottom - edge, 95)
        time.sleep(1.1)
        ui = device.screen()
        button = named(ui, *EARLIER)
        # The floating main header sits inside the scroll view's bounds.
        # Accessibility can expose the paging button while it is still covered.
        header = named(ui, "menu")
        visible_top = max(top, bounds(header)[3]) if header else top
        if enabled(button) and bounds(button)[1] >= visible_top and named(ui, anchor):
            break
    else:
        raise RuntimeError("Could not reach the initial history boundary")
    device.capture("02-before")
    position = bounds(named(ui, anchor))[1]
    device.tap(button)
    ui = device.wait("final page", lambda nodes: named(nodes, *EARLIER) is None
                     and enabled(named(nodes, *LATEST)) and named(nodes, anchor))
    device.capture("03-after")
    shift = bounds(named(ui, anchor))[1] - position
    print("Anchor shift in pixels", shift, flush=True)
    if abs(shift) > 2:
        raise RuntimeError("Loading earlier messages moved the reading position")
    jump = named(ui, *LATEST)
    start, _, end, _ = bounds(jump)
    if end - start > (right - left) // 3:
        raise RuntimeError("The floating arrow reserved a full row")
    device.tap(jump)
    device.wait("live timeline restored", at_end)
    device.capture("04-return")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--anchor", required=True)
    parser.add_argument("--latest", required=True)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.anchor, args.latest)
