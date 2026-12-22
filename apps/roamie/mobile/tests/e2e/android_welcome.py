# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Exercise an unpaired emulator in both languages without a server or credentials."""

import argparse
from pathlib import Path

from android_conversation import Device, PACKAGE, enabled, named, rows


LANGUAGE = ("Language", "语言")
APPEARANCE = ("Appearance", "外观")
SYSTEM = ("Use system setting", "跟随系统")
LIGHT = ("Light", "浅色")
DARK = ("Dark", "深色")


def exercise(device):
    def welcome():
        return device.wait("welcome", lambda ui: all(
            enabled(named(ui, name)) for name in ("scan-ticket", "paste-ticket")
        ))

    def settings():
        return device.wait("local settings", lambda ui: rows(ui, *LANGUAGE) and rows(ui, *APPEARANCE))

    def choose(row, options, requested=None):
        device.tap(rows(settings(), *row)[0])
        choices = device.wait("selected option", lambda ui: any(n["checked"] == "true" for n in ui))
        original = next(pair for pair in options if (named(choices, *pair) or {}).get("checked") == "true")
        target = requested or next(pair for pair in reversed(options) if pair != original)
        device.tap(named(choices, *target))
        current = rows(settings(), *row)[0]["content-desc"]
        if not current.endswith(target):
            raise RuntimeError("Preference did not update")
        return original

    def open_settings():
        device.tap(named(welcome(), "Settings", "设置"))
        if named(settings(), "Notifications", "通知"):
            raise RuntimeError("Unexpected session controls before pairing")

    def back():
        device.adb("shell", "input", "keyevent", "KEYCODE_BACK")

    def check_about():
        device.tap(named(settings(), "About Roamie", "关于 Roamie"))
        panel = device.wait("offline credits", lambda ui: all(
            enabled(named(ui, name)) for name in ("Luce", "Lucide")
        ) and any(n.get("text", "").startswith(("Version ", "版本 ")) for n in ui))
        device.capture("about")
        device.tap(named(panel, "Lucide"))
        device.wait("Lucide license", lambda ui: any(
            "Copyright" in n.get("text", "") for n in ui
        ))
        back()
        settings()

    device.launch()
    open_settings()
    languages = (SYSTEM, ("English",), ("简体中文",))
    appearances = (SYSTEM, LIGHT, DARK)
    language = ("English",) if rows(settings(), "语言") else ("简体中文",)
    original_language = choose(LANGUAGE, languages, language)
    original_appearance = choose(APPEARANCE, appearances)
    visible = settings()
    expected = [rows(visible, *row)[0]["content-desc"] for row in (LANGUAGE, APPEARANCE)]
    device.capture("01-local-settings")
    check_about()
    back()
    welcome()
    device.adb("shell", "am", "force-stop", PACKAGE)
    device.launch()
    welcome()
    device.capture("02-reopened")
    open_settings()
    restored = settings()
    if not all(named(restored, label) for label in expected):
        raise RuntimeError("Cold launch lost preferences")

    # A share with no recipient must not block the next invitation. Neither
    # external entry should leave its old overlay covering local preferences.
    for stage, intent, messages in (
        ("03-no-recipient", ["-a", "android.intent.action.SEND", "-t", "text/plain",
                             "--es", "android.intent.extra.TEXT", "Synthetic", "-n",
                             PACKAGE + "/.bridge.RoamieShareActivity"],
         ("Pair a machine first", "请先配对机器")),
        ("04-invalid-link", ["-a", "android.intent.action.VIEW", "-d", "om://p/invalid", PACKAGE],
         ("This code is invalid", "配对码无效")),
    ):
        device.adb("shell", "am", "start", "-W", *intent)
        device.wait(stage, lambda ui: any(n["text"].startswith(messages) for n in ui))
        device.capture(stage)
        back()
        settings()

    choose(APPEARANCE, appearances, original_appearance)
    choose(LANGUAGE, languages, original_language)
    back()
    welcome()
    device.capture("05-restored")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--artifacts", type=Path)
    args = parser.parse_args()
    exercise(Device(args.serial, args.artifacts, accessible_only=True))
