# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Check chat gestures on an already paired, synthetic Android conversation.

Start in portrait with an empty editor, a short visible assistant reply and
a small landscape photo. This test creates and cancels quotes. It never
submits, speaks, copies or exports anything.
"""

import argparse
import re
from pathlib import Path

from android_conversation import Device, REPLY, bounds, enabled, home, labels, named

COPY_IMAGE = ("Copy image", "复制图片")
SAVE_IMAGE = ("Save image", "保存图片")
SELECT_TEXT = ("Select text", "选择文字")
CHOOSE_PHOTOS = ("Choose photos", "选择照片")


def empty(ui):
    field = named(ui, "composer") or {}
    return (home(ui) and named(ui, "cancel-reply", "send") is None
            and field.get("text") in ("", field.get("hint"), field.get("content-desc")))


def target(ui, text):
    node = named(ui, text)
    if not enabled(node):
        raise RuntimeError("Expected the synthetic reply in the viewport")
    left, top, right, bottom = bounds(node)
    if (left >= right or top >= bottom or top < bounds(named(ui, "menu"))[3]
            or bottom > bounds(named(ui, "composer"))[1]):
        raise RuntimeError("The reply must be fully visible")
    return node


def verify_quote(device, text):
    ui = device.wait(
        "draft quote",
        lambda nodes: enabled(named(nodes, "cancel-reply"))
        and text in (named(nodes, "locate-draft-quote") or {}).get("content-desc", ""),
    )
    device.capture("draft-quote")
    device.tap(named(ui, "locate-draft-quote"))
    ui = device.wait("original and retained quote", lambda nodes:
                     enabled(named(nodes, text)) and enabled(named(nodes, "cancel-reply")))
    device.tap(named(ui, "cancel-reply"))
    return device.wait("empty composer after cancel", empty)


def check_overlay_focus(device, *actions):
    # Touch and accessibility hiding are independent from keyboard navigation.
    # A covered target can still consume Tab without appearing in the compressed tree.
    device.adb("shell", "input", "keyevent", "KEYCODE_TAB")
    ui = device.screen()
    focused = next((node for node in ui if node.get("focused") == "true"), None)
    if not focused or not named([focused], *actions):
        raise RuntimeError("Keyboard focus escaped the visible overlay actions")
    if device.has_docked_keyboard():
        raise RuntimeError("Tab reopened the keyboard under the photo viewer")


def exercise(device, machine, message, photo):
    ui = device.wait("main conversation", home)
    if machine not in labels(named(ui, "conversation-details") or {}) or not empty(ui):
        raise RuntimeError("Expected the named test machine and an empty draft")
    if any(re.search(r"^(turn|active)\s*#?\s*\d+", label, re.I)
           for node in ui for label in labels(node)):
        raise RuntimeError("A technical counter was visible in chat")
    preview = ("Preview " + photo, "预览 " + photo)

    def preview_loaded(nodes):
        tile = named(nodes, *preview)
        return enabled(tile) and "photo-preview" in labels(tile)

    ui = device.wait("inline photo before scrolling or opening it", preview_loaded)
    device.capture("chat")

    # Android Back may hide only the keyboard and leave focus on the field.
    # Exercise a second focus request when this emulator offers a soft IME.
    device.tap(named(ui, "composer"))
    ui = device.wait("focused composer", lambda nodes:
                     (named(nodes, "composer") or {}).get("focused") == "true")
    soft_keyboard = device.has_docked_keyboard()
    print("Docked keyboard:", soft_keyboard, flush=True)
    if soft_keyboard:
        device.adb("shell", "input", "keyevent", "BACK")
        ui = device.wait("conversation after keyboard dismissal", empty)

    left, top, right, bottom = bounds(target(ui, message))
    x, y = (left + right) // 2, (top + bottom) // 2
    width = bounds(named(ui, "recording-control"))[2]
    travel = width // 4
    if x + travel >= width:
        raise RuntimeError("Choose a left-aligned reply")

    # The drag must be reversible while the finger remains on the glass.
    device.adb("shell", f"input motionevent DOWN {x} {y}; "
               f"input motionevent MOVE {x + travel // 2} {y}; "
               f"input motionevent MOVE {x + travel} {y}; "
               f"input motionevent MOVE {x + 2} {y}; input motionevent UP {x} {y}")
    ui = device.wait("retracted swipe", empty)
    device.adb("shell", "input", "swipe", x, y, x + travel, y, 315)
    if soft_keyboard:
        device.wait("reply reopens the keyboard", lambda nodes:
                    enabled(named(nodes, "cancel-reply"))
                    and device.has_docked_keyboard())
    ui = verify_quote(device, message)
    device.tap(target(ui, message), hold_ms=550)
    ui = device.wait("text menu", lambda nodes: enabled(named(nodes, *REPLY))
                     and enabled(named(nodes, *SELECT_TEXT)) and not named(nodes, *SAVE_IMAGE))
    device.capture("text-menu")
    device.adb("shell", "input", "keyevent", "BACK")
    ui = device.wait("return from text menu", empty)
    device.tap(named(ui, *preview), hold_ms=550)
    ui = device.wait("image menu", lambda nodes: enabled(named(nodes, *REPLY))
                     and enabled(named(nodes, *SAVE_IMAGE)) and enabled(named(nodes, *COPY_IMAGE))
                     and not named(nodes, *SELECT_TEXT) and not named(nodes, "photo-viewer"))
    device.capture("image-menu")
    device.adb("shell", "input", "keyevent", "BACK")
    ui = device.wait("preview after image menu", lambda nodes: empty(nodes) and preview_loaded(nodes))
    device.tap(named(ui, *preview))
    ui = device.wait("loaded viewer", lambda nodes: enabled(named(nodes, "photo-viewer"))
                     and enabled(named(nodes, "zoom-photo"))
                     and enabled(named(nodes, "reply-to-photo"))
                     and not named(nodes, "composer"))
    device.capture("viewer")
    check_overlay_focus(device, "close-photo", "zoom-photo", "photo-options", "reply-to-photo")
    device.tap(named(ui, "photo-options"))
    device.wait("photo actions", lambda nodes: enabled(named(nodes, *SAVE_IMAGE))
                and enabled(named(nodes, *COPY_IMAGE)))
    check_overlay_focus(device, *SAVE_IMAGE, *COPY_IMAGE, "Open with another app", "用其他应用打开")
    device.adb("shell", "input", "keyevent", "BACK")
    ui = device.wait("back closes only photo actions", lambda nodes:
                     enabled(named(nodes, "close-photo")) and not named(nodes, *SAVE_IMAGE))
    _, _, right, bottom = bounds(named(ui, "photo-viewer"))
    x, y = right // 2, bottom // 2
    device.adb("shell", "input", "swipe", x, y, x, y + bottom // 28, 310)
    device.wait("short pull springs back", lambda nodes: enabled(named(nodes, "close-photo")))
    device.adb("shell", "input", "swipe", x, y, x, y + bottom // 3, 420)
    ui = device.wait("long pull restores the preview", lambda nodes: empty(nodes) and preview_loaded(nodes))
    device.tap(named(ui, *preview))
    ui = device.wait("reply to current photo", lambda nodes: enabled(named(nodes, "reply-to-photo")))
    device.tap(named(ui, "reply-to-photo"))
    ui = device.wait("return to composer with a photo quote", lambda nodes:
                     enabled(named(nodes, "locate-draft-quote"))
                     and enabled(named(nodes, "cancel-reply")) and not named(nodes, "photo-viewer"))
    device.capture("photo-quote")
    device.tap(named(ui, "cancel-reply"))
    ui = device.wait("empty after cancelling photo quote", empty)
    device.tap(named(ui, "add-attachment"))
    device.wait("attachment choices", lambda nodes: enabled(named(nodes, *CHOOSE_PHOTOS)))
    device.capture("attachments")
    device.adb("shell", "input", "keyevent", "BACK")
    ui = device.wait("return from attachments", empty)
    device.tap(named(ui, "conversation-details"))
    ui = device.wait("conversation profile", lambda nodes: enabled(named(nodes, "open-library")))
    device.capture("profile")
    device.tap(named(ui, "open-library"))
    ui = device.wait("profile opens confirmed files", preview_loaded)
    device.capture("library")
    device.tap(named(ui, *preview))
    device.wait("library opens the viewer", lambda nodes: enabled(named(nodes, "close-photo")))
    device.adb("shell", "input", "keyevent", "BACK")
    device.wait("return to the same attachment grid", preview_loaded)
    device.adb("shell", "input", "keyevent", "BACK")
    device.wait("return from the library", lambda nodes: enabled(named(nodes, "open-library")))
    device.adb("shell", "input", "keyevent", "BACK")
    device.wait("main chat with the original preview and no abandoned quote",
                lambda nodes: empty(nodes) and preview_loaded(nodes))
    device.capture("return")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--machine", required=True, help="Display name of the disposable pairing")
    parser.add_argument("--message", required=True, help="Exact short assistant reply")
    parser.add_argument("--photo", required=True, help="Filename of the visible test image")
    parser.add_argument("--artifacts", type=Path, help="New directory for synthetic screenshots")
    args = parser.parse_args()
    device = Device(args.serial, args.artifacts, accessible_only=True)
    exercise(device, args.machine, args.message, args.photo)
