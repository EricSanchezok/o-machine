# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Verify source navigation or long albums and add the exact selection to an empty draft.

Use an isolated emulator with synthetic history. Never send or export a file.
"""

import argparse
import re
from pathlib import Path

from android_conversation import Device, bounds, enabled, home, named


def select_last_photo(device, tap, first, last, count):
    total = int(count)
    if not 37 <= total <= 100 or first == last:
        raise ValueError("Use 37–100 test photos with distinct first and last names")
    forward = ("Next image", "下一张图片")

    def viewing(nodes):
        return (named(nodes, "photo-viewer") or {}).get("content-desc")

    tap("libraryPhotos")
    tap("Preview " + first, "预览 " + first)
    ui = device.wait("first photo", lambda nodes:
                     viewing(nodes) == first and enabled(named(nodes, "zoom-photo")))
    left, top, right, bottom = bounds(named(ui, "photo-viewer"))
    inset = (right - left) // 7
    middle = (top + bottom) // 2
    device.adb("shell", "input", "swipe", right - inset, middle, left + inset, middle, 285)
    ui = device.wait("swipe to next photo", lambda nodes:
                     viewing(nodes) not in (None, first) and enabled(named(nodes, *forward)))
    device.capture("after-swipe")
    # The next button stays in place. Turn pages faster than large images
    # can finish loading, then check the real selection beyond the first page.
    for _ in range(2, total):
        device.tap(named(ui, *forward))
    device.wait("decoded last photo across pages", lambda nodes:
                viewing(nodes) == last and enabled(named(nodes, "zoom-photo"))
                and named(nodes, *forward) is not None and not enabled(named(nodes, *forward))
                and named(nodes, f"{total} of {total}", f"第 {total} 张，共 {total} 张"))
    device.capture("last-photo")
    tap("photo-options")
    tap("Add to chat", "放入对话")
    return last


def find_and_select_document(device, tap, document):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,100}", document):
        raise ValueError("Use an ASCII test filename supported by Android input text")

    def find_document(*labels):
        tap("libraryDocuments")
        tap("library-search")
        device.adb("shell", "input", "text", document)
        ui = device.wait("filtered result", lambda nodes:
                         (named(nodes, "library-search") or {}).get("text") == document
                         and enabled(named(nodes, *labels)))
        return named(ui, *labels)

    def visible_source(nodes):
        if not home(nodes) or named(nodes, "Quoted message", "引用的消息"):
            return False
        target = named(nodes, document)
        if not target:
            return False
        _, top, _, bottom = bounds(target)
        return bounds(named(nodes, "menu"))[3] < top < bottom < bounds(named(nodes, "composer"))[1]

    item = find_document("Preview " + document, "预览 " + document)
    device.capture("filtered-files")
    device.tap(item, hold_ms=680)
    tap("library-source")
    device.wait("source row in viewport", visible_source)
    device.capture("source-row")

    tap("add-attachment")
    tap("pick-library")
    item = find_document("Add to chat, " + document, "放入对话, " + document)
    device.tap(item)
    return document


def exercise(device, machine, document, album):
    def empty(nodes):
        field = named(nodes, "composer") or {}
        return (home(nodes) and named(nodes, "cancel-reply", "send") is None
                and field.get("text") in ("", field.get("hint"), field.get("content-desc")))

    def tap(*labels):
        ui = device.wait("ready control", lambda nodes: enabled(named(nodes, *labels)))
        device.tap(named(ui, *labels))

    device.wait("empty test conversation", lambda nodes: empty(nodes) and named(nodes, machine))
    tap("conversation-details")
    tap("open-library")
    selection = (select_last_photo(device, tap, *album) if album
                 else find_and_select_document(device, tap, document))
    remove = ("Remove " + selection, "移除 " + selection)
    ui = device.wait("editable, unsent attachment", lambda nodes:
                     home(nodes) and enabled(named(nodes, "send")) and enabled(named(nodes, *remove)))
    device.capture("unsent-attachment")
    device.tap(named(ui, *remove))
    device.wait("original empty editor", empty)
    device.capture("removed-attachment")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--machine", required=True)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--document")
    target.add_argument("--album", nargs=3, metavar=("FIRST", "LAST", "COUNT"))
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.machine, args.document, args.album)
