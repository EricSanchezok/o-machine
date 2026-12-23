# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Find an older document, verify its actual row and add it to an empty draft.

Use an isolated emulator with synthetic history. Never send or export a file.
"""

import argparse
import re
from pathlib import Path

from android_conversation import Device, bounds, enabled, home, named


def exercise(device, machine, document):
    if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,100}", document):
        raise ValueError("Use an ASCII test filename supported by Android input text")

    def empty(nodes):
        field = named(nodes, "composer") or {}
        return (home(nodes) and named(nodes, "cancel-reply", "send") is None
                and field.get("text") in ("", field.get("hint"), field.get("content-desc")))

    def tap(*labels):
        ui = device.wait("ready control", lambda nodes: enabled(named(nodes, *labels)))
        device.tap(named(ui, *labels))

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

    device.wait("empty test conversation", lambda nodes: empty(nodes) and named(nodes, machine))
    tap("conversation-details")
    tap("open-library")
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
    remove = ("Remove " + document, "移除 " + document)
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
    parser.add_argument("--document", required=True)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts), args.machine, args.document)
