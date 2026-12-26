# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Read a synthetic channel from another paired emulator. Send no messages.

Use 51–100 short messages, the last quoting the first. Supply the text of
the oldest message in the latest 50 as the anchor and the original as the
quote. Each test marker should be unique and fit on a single line.
"""

import argparse
import re
import time
from pathlib import Path

from android_conversation import Device, bounds, enabled, home, named


CHANNELS = ("Other channels", "其他频道")
SEARCH = ("Search", "搜索")
READ_ONLY = ("Read only · Messages belong to another channel", "只读 · 消息来自其他频道")
MISSING = ("Original message unavailable", "原消息暂不可用")
EARLIER = ("Load earlier messages", "加载更早的消息")
LATEST = ("Jump to latest", "回到最新消息")
BACK = ("Back", "返回")


def read_only(ui, title):
    return (named(ui, title) is not None and named(ui, *READ_ONLY) is not None
            and named(ui, "composer", "send") is None)


def scroll_to_start(device, title, anchor):
    # Android can expose a clipped paging button before the scroll reaches
    # the edge. One more drag exercises clamping at the real history boundary.
    reached_button = False
    for _ in range(12):
        ui = device.wait("read-only history", lambda nodes: read_only(nodes, title))
        at_button = enabled(named(ui, *EARLIER)) and named(ui, anchor) is not None
        if at_button and reached_button:
            return ui
        reached_button = at_button
        view = next(node for node in ui if node.get("scrollable") == "true")
        left, top, right, bottom = bounds(view)
        x = (left + right) // 2
        margin = (bottom - top) // 5
        device.adb("shell", "input", "swipe", x, top + margin, x, bottom - margin, 180)
        time.sleep(0.6)
    raise RuntimeError("No earlier page and anchor in the same viewport")


def exercise(device, source, anchor, quote):
    query = source.split(":", 1)[-1]
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", query):
        raise ValueError("Use a short test channel name")
    device.launch()
    ui = device.wait("main conversation", home)
    device.tap(named(ui, "menu"))
    ui = device.wait("channel entry", lambda nodes: enabled(named(nodes, *CHANNELS)))
    device.tap(named(ui, *CHANNELS))
    ui = device.wait("channel directory", lambda nodes: enabled(named(nodes, *SEARCH)))
    device.tap(named(ui, *SEARCH))
    device.adb("shell", "input", "text", query)

    def results(nodes):
        return [node for node in nodes if node.get("resource-id") == "channel-entry"]

    def filtered(nodes):
        return (named(nodes, query) is not None and len(results(nodes)) == 1
                and named(nodes, *READ_ONLY) is None)

    ui = device.wait("filtered result", filtered)
    title = results(ui)[0]["content-desc"].split(", ", 1)[0]
    if not title or title == source:
        raise RuntimeError("Channel title is empty or contains a raw source ID")
    device.tap(results(ui)[0])
    device.wait("unavailable original", lambda nodes: read_only(nodes, title)
                and named(nodes, *MISSING) is not None and named(nodes, quote) is None)
    device.capture("01-missing")
    ui = scroll_to_start(device, title, anchor)
    position = bounds(named(ui, anchor))[1]
    device.capture("02-before")
    device.tap(named(ui, *EARLIER))
    ui = device.wait("adjacent page", lambda nodes: read_only(nodes, title)
                     and named(nodes, *EARLIER) is None and enabled(named(nodes, *LATEST)))
    device.capture("03-after")
    row = named(ui, anchor)
    if row is None:
        raise RuntimeError("Lost the visible anchor")
    shift = bounds(row)[1] - position
    print("Anchor shift in pixels", shift, flush=True)
    if abs(shift) > 2:
        raise RuntimeError("Loading history moved the reading position")
    device.tap(named(ui, *LATEST))
    device.wait("restored original", lambda nodes: read_only(nodes, title)
                and named(nodes, quote) is not None and named(nodes, *MISSING) is None)
    device.capture("04-resolved")
    device.adb("shell", "input", "keyevent", "KEYCODE_BACK")
    ui = device.wait("system back retained search", filtered)
    device.tap(results(ui)[0])
    ui = device.wait("reopened channel", lambda nodes: read_only(nodes, title))
    device.tap(named(ui, *BACK))
    ui = device.wait("header back retained search", filtered)
    device.capture("05-return")
    device.tap(named(ui, *BACK))
    device.wait("returned to main", home)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--anchor", required=True)
    parser.add_argument("--quote", required=True)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.source, args.anchor, args.quote)
