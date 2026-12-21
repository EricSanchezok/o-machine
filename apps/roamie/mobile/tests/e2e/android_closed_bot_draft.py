# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Inspect a file-only draft after another client closes a disposable Bot.

Start with an empty, idle Bot on a paired emulator. Attach a synthetic photo
without sending it, then close the Bot from a separate client. This check
leaves the selection intact.
"""

import argparse
from pathlib import Path

from android_conversation import Device, enabled, named, rows


def exercise(device, bot, photo):
    def back():
        device.adb("shell", "input", "keyevent", "KEYCODE_BACK")

    def draft_row(ui):
        matches = rows(ui, "View local draft,", "查看本机草稿,")
        return matches[0] if len(matches) == 1 else None

    def draft_ready(ui):
        return named(ui, bot) and enabled(draft_row(ui)) and not named(ui, "composer", "send")

    def open_draft():
        ui = device.wait("closed Bot with unsent files", draft_ready)
        if named(ui, "Send an instruction to get started.", "发条消息，开始对话吧。"):
            raise RuntimeError("A closed Bot still invites new instructions")
        device.tap(draft_row(ui))
        return device.wait("photo draft", has_photo)

    def has_photo(ui):
        return (enabled(named(ui, "Preview " + photo, "预览 " + photo))
                and enabled(named(ui, "Remove " + photo, "移除 " + photo)))

    draft = open_draft()
    if named(draft, "Send original photos", "发送原图", "Copy", "复制"):
        raise RuntimeError("Expected a file-only draft with no sending options")
    device.capture("01-unsent-photo")
    device.tap(named(draft, "Preview " + photo, "预览 " + photo))
    device.wait("full screen photo", lambda ui: enabled(named(ui, "close-photo")) and not has_photo(ui))
    back()
    device.wait("return to unsent photo", has_photo)
    back()
    device.wait("return to closed Bot", draft_ready)
    back()
    confirmation = device.wait("discard confirmation", lambda ui: enabled(named(ui, "Discard", "放弃")))
    device.tap(named(confirmation, "Cancel", "取消"))
    open_draft()
    device.capture("02-preserved-after-cancel")
    back()
    device.wait("draft still available", draft_ready)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--bot", required=True, help="Disposable Bot name")
    parser.add_argument("--photo", required=True, help="Filename of the staged photo")
    parser.add_argument("--artifacts", type=Path, help="New directory for synthetic screenshots")
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts, accessible_only=True), args.bot, args.photo)
