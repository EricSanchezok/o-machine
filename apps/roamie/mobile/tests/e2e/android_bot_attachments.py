# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Verify attachment ownership on an installed, paired Roamie emulator.

Open a disposable idle Bot from the directory. Select one synthetic photo
and leave the text empty. The test cancels an external share, confirms the
original selection survived, then sends the photo and immediately leaves.
The test compares filenames. Reusing bytes already stored under another
name can return that earlier name, so use a distinct synthetic image.
Use a private test OMS with a model that follows a one-line instruction.
"""

import argparse
import secrets
from pathlib import Path

from android_conversation import PACKAGE, Device, bounds, enabled, named, rows


def exercise(device, bot, photo):
    def has_photo(ui):
        files = rows(ui, "Remove ", "移除 ")
        return len(files) == 1 and enabled(named(files, "Remove " + photo, "移除 " + photo))

    def go_back():
        device.adb("shell", "input", "keyevent", "KEYCODE_BACK")

    ui = device.wait("a staged test photo", lambda ui: has_photo(ui) and named(ui, bot))
    if named(ui, "Send original photos", "发送原图"):
        raise RuntimeError("The conversation editor must prepare selected photos automatically")
    field = named(ui, "composer")
    if not enabled(field) or field.get("text") not in ("", field.get("hint"), field.get("content-desc")):
        raise RuntimeError("The Bot editor must be empty")
    marker = "Pine" + secrets.token_hex(3)
    prompt = "Reply with only " + marker
    device.tap(field)
    device.adb("shell", "input", "text", prompt.replace(" ", "%s"))

    def ready(nodes):
        return (has_photo(nodes) and enabled(named(nodes, "send"))
                and (named(nodes, "composer") or {}).get("text") == prompt)

    device.wait("text and image", ready)
    device.adb(
        "shell", "am", "start", "-W", "-a", "android.intent.action.SEND",
        "-n", PACKAGE + "/.bridge.RoamieShareActivity", "-t", "text/plain",
        "--es", "android.intent.extra.TEXT", "UnsentTestShare",
    )
    share = device.wait("share review", lambda ui: named(ui, "UnsentTestShare") and not named(ui, "composer"))
    device.tap(named(share, "Main conversation", "主对话"))
    recipients = device.wait("named recipient", lambda ui: enabled(named(ui, bot)))
    if named(recipients, "composer") or named(recipients, "UnsentTestShare"):
        raise RuntimeError("An underlying page is still accessible")
    device.capture("01-recipient")
    device.tap(named(recipients, bot))
    device.wait("selected recipient", lambda ui: enabled(named(ui, "Send to " + bot, "发送给 " + bot)))
    go_back()
    device.wait("cancelled share with intact draft", ready)
    device.capture("02-preserved")
    for source in ("header", "system"):
        if source == "header":
            device.tap(named(device.screen(), "Back", "返回"))
        else:
            go_back()
        alert = device.wait("unsent photo confirmation", lambda ui: enabled(named(ui, "Discard", "放弃")))
        device.capture("03-confirm-" + source)
        device.tap(named(alert, "Cancel", "取消"))
        device.wait("unchanged draft", ready)

    button = named(device.wait("ready to send", ready), "send")
    left, top, right, bottom = bounds(button)
    x, y = (left + right) // 2, (top + bottom) // 2
    # One shell invocation. No screenshot or wait between Send and Back.
    device.adb("shell", f"input tap {x} {y} && input keyevent KEYCODE_BACK")
    directory = device.wait("directory after Send", lambda ui: rows(ui, bot + ",") and not named(ui, "composer"))
    device.capture("04-left")
    device.tap(rows(directory, bot + ",")[0])
    result = device.wait(
        "reply to the photo", lambda ui: named(ui, marker) and named(ui, prompt)
        and enabled(named(ui, "composer")) and not has_photo(ui), timeout=70,
    )
    instructions = [node for node in result if node.get("content-desc") == prompt]
    if len(instructions) != 1:
        raise RuntimeError("Expected exactly one matching Bot instruction")
    # Scope the check to the new message. A previous test may have used
    # the same image in another visible row of this inverted list.
    controls = [node for node in result if node.get("clickable") == "true"]
    index = controls.index(instructions[0])
    if index == 0 or not named(controls[index - 1:index], "Preview " + photo, "预览 " + photo):
        raise RuntimeError("The new instruction did not include the selected photo")
    device.capture("05-delivered")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--photo", required=True, help="Filename of the selected synthetic photo")
    parser.add_argument("--bot", required=True, help="Unique name in the Bot directory")
    parser.add_argument("--artifacts", type=Path, help="New directory for synthetic screenshots")
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts, accessible_only=True), args.bot, args.photo)
