# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Interrupt live overlays on an installed, paired disposable emulator.

Start on the main conversation with an empty composer and management access.
The sharing payload is synthetic and the pairing link is intentionally invalid.
The test never submits a Bot, sends a message or grants microphone permission.
"""

import argparse
from pathlib import Path

from android_conversation import BOTS, PACKAGE, Device, enabled, home, named


CREATE_BOT = ("Create Bot", "创建 Bot")
BOT_NAME = ("Bot name", "Bot 名称")
PICK_PHOTOS = ("Choose photos", "选择照片")
RECORD = ("Cancel recording", "取消录音", "Allow microphone access", "允许使用麦克风")
SHARE_TEXT = "UnsentOverlayCheck"


def exercise(device):
    def back():
        device.adb("shell", "input", "keyevent", "KEYCODE_BACK")

    def chat():
        return device.wait("main conversation", lambda ui: home(ui) and not named(
            ui, *PICK_PHOTOS, *RECORD, *CREATE_BOT, SHARE_TEXT,
        ))

    def directory():
        return device.wait(
            "Bot directory",
            lambda ui: enabled(named(ui, *CREATE_BOT)) and not named(ui, *BOT_NAME, SHARE_TEXT),
        )

    def interrupt_with_share(hidden):
        device.adb(
            "shell", "am", "start", "-W", "-a", "android.intent.action.SEND",
            "-n", PACKAGE + "/.bridge.RoamieShareActivity", "-t", "text/plain",
            "--es", "android.intent.extra.TEXT", SHARE_TEXT,
        )

        def reviewing(ui):
            return named(ui, SHARE_TEXT) and not named(ui, *hidden, "composer")

        share = device.wait("isolated share review", reviewing)
        device.tap(named(share, "Main conversation", "主对话"))
        device.wait(
            "recipient above share",
            lambda ui: named(ui, "Choose a recipient", "选择收件人")
            and not named(ui, SHARE_TEXT, *hidden),
        )
        back()
        device.wait("Back dismissed only the recipient picker", reviewing)
        back()

    def interrupt_with_link(hidden):
        device.adb(
            "shell", "am", "start", "-W", "-a", "android.intent.action.VIEW",
            "-d", "om://p/invalid-overlay-test", PACKAGE,
        )
        device.wait("invalid invitation", lambda ui: enabled(named(ui, "Done", "完成")))
        back()
        device.wait(
            "Back dismissed only the dialog",
            lambda ui: enabled(named(ui, "scan-ticket")) and not named(ui, *hidden, "Done", "完成"),
        )
        back()

    device.tap(named(chat(), "Add attachment", "添加附件"))
    device.wait("attachment menu", lambda ui: enabled(named(ui, *PICK_PHOTOS)))
    interrupt_with_share(PICK_PHOTOS)
    chat()
    device.capture("01-dismissed-attachment-menu")

    device.tap(named(chat(), "recording-control"))
    device.wait("recording controls", lambda ui: enabled(named(ui, *RECORD)))
    interrupt_with_link(RECORD)
    chat()
    device.capture("02-dismissed-recording-controls")

    device.tap(named(chat(), "menu"))
    menu = device.wait("side menu", lambda ui: enabled(named(ui, *BOTS)))
    device.tap(named(menu, *BOTS))
    device.tap(named(directory(), *CREATE_BOT))
    form = device.wait("Bot creation", lambda ui: enabled(named(ui, *BOT_NAME)))
    name = "UnsentBotName"
    device.tap(named(form, *BOT_NAME))
    device.adb("shell", "input", "text", name)
    device.wait("unsaved Bot name", lambda ui: named(ui, name))
    interrupt_with_link(BOT_NAME)
    device.tap(named(directory(), *CREATE_BOT))
    device.wait("preserved Bot name", lambda ui: named(ui, name))
    device.capture("03-preserved-form")
    back()
    directory()
    back()
    chat()
    device.capture("04-returned-to-chat")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--artifacts", type=Path, help="New directory for synthetic screenshots")
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts, accessible_only=True))
