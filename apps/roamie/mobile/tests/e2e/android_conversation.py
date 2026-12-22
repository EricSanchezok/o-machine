# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Exercise an installed Roamie APK against a disposable, model-backed OMS.

Start with an unpaired emulator. Pipe one temporary full invitation into
stdin. Choose an idle Bot with recent execution history and no existing drafts
on this device. Only synthetic content belongs in this test.
"""

import argparse
import re
import secrets
import shlex
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path


PACKAGE = "dev.omachine.roamie"
BOTS = ("Bots", "Bot")
REPLY = ("Reply", "引用回复")
PROCESS_SHEET = ("Activity", "执行过程")


def labels(node):
    return tuple(node.get(key, "") for key in ("resource-id", "content-desc", "text"))


def named(nodes, *names):
    return next((node for node in nodes if any(name in labels(node) for name in names)), None)


def rows(nodes, *prefixes):
    return [node for node in nodes if node.get("content-desc", "").startswith(prefixes)]


def enabled(node):
    return node is not None and node.get("enabled") == "true"


def bounds(node):
    return tuple(map(int, re.findall(r"-?\d+", node["bounds"])))


class Device:
    def __init__(self, serial, artifacts, *, accessible_only=False):
        if not re.fullmatch(r"emulator-[0-9]{4,5}", serial):
            raise ValueError("Select a local Android emulator")
        self.serial = serial
        self.artifacts = artifacts
        self.accessible_only = accessible_only
        if self.adb("shell", "getprop", "ro.kernel.qemu").strip() != b"1":
            raise RuntimeError("This test requires an emulator")
        if artifacts:
            artifacts.mkdir(mode=0o700, parents=True, exist_ok=False)

    def adb(self, *args, body=b""):
        # Even read-only ADB commands must never inherit the invitation pipe.
        result = subprocess.run(
            ["adb", "-s", self.serial, *map(str, args)],
            input=body, capture_output=True, timeout=20,
        )
        if result.returncode:
            raise RuntimeError(f"ADB {args[0]} failed")
        return result.stdout

    def screen(self):
        # The full tree also exposes the layout behind aria-hidden overlays.
        query = ("--compressed",) if self.accessible_only else ()
        xml = self.adb("exec-out", "uiautomator", "dump", *query, "/dev/tty")
        start = xml.find(b"<hierarchy")
        end = xml.find(b"</hierarchy>")
        if start < 0 or end < 0:
            return []
        root = ET.fromstring(xml[start:end + len(b"</hierarchy>")])
        return [
            node.attrib for node in root.iter("node")
            if node.get("package") == PACKAGE and node.get("visible-to-user") != "false"
        ]

    def wait(self, stage, ready, timeout=25):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            nodes = self.screen()
            if ready(nodes):
                return nodes
            time.sleep(0.25)
        # Never include a UI dump, invitation or server response in CI output.
        raise RuntimeError("Timed out waiting for " + stage)

    def capture(self, stage):
        print("Verified", stage, flush=True)
        if self.artifacts:
            (self.artifacts / (stage + ".png")).write_bytes(self.adb("exec-out", "screencap", "-p"))

    def tap(self, node, *, hold_ms=0):
        if not enabled(node):
            raise RuntimeError("Expected a ready control")
        x, y, right, bottom = bounds(node)
        if x >= right or y >= bottom:
            raise RuntimeError("Control is outside the visible viewport")
        center = ((x + right) // 2, (y + bottom) // 2)
        if hold_ms:
            self.adb("shell", "input", "swipe", *center, *center, hold_ms)
        else:
            self.adb("shell", "input", "tap", *center)
        time.sleep(0.35)

    def launch(self):
        self.adb(
            "shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
            "-c", "android.intent.category.LAUNCHER", "-n", PACKAGE + "/.MainActivity",
        )

    def find_process(self, ui):
        # An inverted list can report buttons behind the composer. Check the
        # actual viewport after every gesture, including the final one.
        remaining_swipes = 24
        while True:
            timeline = next((node for node in ui if node["class"] == "android.widget.ScrollView"), None)
            if not timeline:
                break
            left, top, right, bottom = bounds(timeline)
            for action in ui:
                if action.get("resource-id") != "bot-process":
                    continue
                if not enabled(action) or action.get("clickable") != "true":
                    continue
                x, y, end, lower = bounds(action)
                if left <= x < end <= right and top <= y < lower <= bottom:
                    return action
            if not remaining_swipes:
                break
            remaining_swipes -= 1
            center = (left + right) // 2
            inset = (bottom - top) // 4
            start, stop = top + inset, bottom - inset
            self.adb("shell", "input", "swipe", center, start, center, stop, 680)
            ui = self.wait("Bot timeline", lambda nodes: enabled(named(nodes, "composer")))
        raise RuntimeError("Could not reach the requested action in the Bot timeline")

    def pair(self, machine_id):
        self.launch()
        self.wait("unpaired welcome", lambda ui: enabled(named(ui, "scan-ticket")))
        self.capture("01-welcome")
        uri = sys.stdin.buffer.readline(16385).decode().strip()
        if not re.fullmatch(r"om://p/[^\s]{1,16376}", uri):
            raise ValueError("Expected one short-lived pairing link on stdin")
        # Send the command via stdin. The URI is never a host process argument.
        command = "am start -a android.intent.action.VIEW -d " + shlex.quote(uri) + " " + PACKAGE
        self.adb("shell", "-T", body=(command + "\n").encode())
        ui = self.wait("pairing confirmation", lambda ui: enabled(named(ui, "confirm-pair")))
        if named(ui, machine_id) is None:
            raise RuntimeError("Machine ID mismatch, leaving invitation unredeemed")
        self.tap(named(ui, "confirm-pair"))
        self.wait("main conversation", home, timeout=50)
        self.capture("02-paired")

    def has_docked_keyboard(self):
        # Handwriting toolbars report mInputShown even when their inset has
        # zero height. Back would close the conversation in that case.
        displays = self.adb("shell", "dumpsys", "window", "displays")
        frame = re.search(rb"\btype=ime frame=\[-?\d+,(-?\d+)\]\[-?\d+,(-?\d+)\]"
                          rb"[^\n]*?\bvisible=(true|false)", displays)
        if frame:
            top, bottom, visible = frame.groups()
            return visible == b"true" and int(bottom) > int(top)
        # Older emulators do not expose the keyboard's inset source.
        return b"mInputShown=true" in self.adb("shell", "dumpsys", "input_method")

    def send(self, marker):
        ui = self.wait("ready composer", lambda ui: enabled(named(ui, "composer")))
        field = named(ui, "composer")
        if field.get("text") and field.get("text") not in (field.get("hint"), field.get("content-desc")):
            raise RuntimeError("Composer is not empty")
        self.tap(field)
        prompt = "Reply with only " + marker
        self.adb("shell", "input", "text", prompt.replace(" ", "%s"))
        ui = self.wait(
            "typed message",
            lambda ui: enabled(named(ui, "send")) and (named(ui, "composer") or {}).get("text") == prompt,
        )
        self.tap(named(ui, "send"))
        if self.has_docked_keyboard():
            self.adb("shell", "input", "keyevent", "KEYCODE_BACK")
        return self.wait("a matching model reply", lambda ui: named(ui, marker) is not None, timeout=70)


def home(ui):
    return enabled(named(ui, "menu")) and enabled(named(ui, "composer"))


def check_voice_entry(device):
    """Opening a call or inspecting privacy must not start recording."""
    privacy = ("Voice privacy", "语音与隐私")
    ui = device.wait("voice entry", lambda ui: home(ui) and enabled(named(ui, "voice-chat")))
    device.tap(named(ui, "voice-chat"))
    ui = device.wait("ready to talk", lambda ui: enabled(named(ui, "start-call"))
                     and enabled(named(ui, *privacy)))
    if named(ui, "Listening", "我在听", "Mute microphone", "静音", "Hands-free", "免提对话"):
        raise RuntimeError("Unexpected call controls or status before starting a call")
    device.capture("voice-ready")
    device.tap(named(ui, *privacy))
    device.wait("voice privacy information", lambda ui: any(
        "voice service" in n.get("text", "") or "语音服务" in n.get("text", "") for n in ui
    ))
    device.capture("voice-privacy")
    device.adb("shell", "input", "keyevent", "KEYCODE_BACK")
    device.wait("ready after dismissal", lambda ui: enabled(named(ui, "start-call"))
                and not named(ui, "Close", "关闭"))
    device.adb("shell", "input", "keyevent", "KEYCODE_BACK")
    device.wait("return to conversation", home)


def exercise(device, bot, require_tool_names):
    check_voice_entry(device)
    # Separate markers distinguish these replies from previous Bot history.
    suffix = str(1000 + secrets.randbelow(9000))
    first, second, followup = ("Harbor" + suffix, "Pine" + suffix, "Orchid" + suffix)
    print("Synthetic turn suffix", suffix, flush=True)
    ui = device.send(first)
    device.tap(named(ui, first), hold_ms=550)
    ui = device.wait("reply action", lambda ui: enabled(named(ui, *REPLY)))
    device.tap(named(ui, *REPLY))
    device.wait(
        "selected quote",
        lambda ui: home(ui) and enabled(named(ui, "cancel-reply"))
        and first in (named(ui, "locate-draft-quote") or {}).get("content-desc", ""),
    )
    device.capture("03-quote")
    ui = device.send(second)
    device.capture("04-replied")
    device.tap(named(ui, "menu"))
    ui = device.wait("Bot menu", lambda ui: enabled(named(ui, *BOTS)))
    device.tap(named(ui, *BOTS))
    ui = device.wait("one visible test Bot", lambda ui: len(rows(ui, bot + ", ")) == 1)
    device.tap(rows(ui, bot + ", ")[0])
    inspect_execution(device, bot, require_tool_names)
    device.send(followup)
    device.capture("06-followup")
    device.adb("shell", "am", "force-stop", PACKAGE)
    device.launch()
    device.wait("main conversation after a cold launch", lambda ui: home(ui) and named(ui, second) is not None)
    device.capture("07-cold-return")


def inspect_execution(device, bot, require_tool_names):
    timeline = device.wait(
        "Bot timeline",
        lambda ui: enabled(named(ui, "composer")) and named(ui, bot) is not None
        and (named(ui, "bot-process") or any(n.get("scrollable") == "true" for n in ui)),
    )
    heading = device.find_process(timeline)
    device.tap(heading)
    details = device.wait("activity sheet", lambda ui: named(ui, *PROCESS_SHEET) is not None)
    device.capture("05-execution")
    tool = named(details, "bot-tool")
    if require_tool_names or enabled(tool):
        device.tap(tool)
        device.wait("original tool name", lambda ui: any(
            re.fullmatch(r"spawn|patch_bot|stop|close|send|talk|query_bots|read_blob|read_skill|ext_\w+", item)
            for node in ui for item in labels(node)
        ))
        device.capture("05-tool-names")
    device.adb("shell", "input", "keyevent", "KEYCODE_BACK")
    restored = device.wait("Bot timeline after dismissal", lambda ui:
                           enabled(named(ui, "composer")) and named(ui, *PROCESS_SHEET) is None
                           and named(ui, heading["content-desc"]) is not None)
    if abs(bounds(named(restored, heading["content-desc"]))[1] - bounds(heading)[1]) > 8:
        raise RuntimeError("Inspecting an activity moved the conversation")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    parser.add_argument("--machine-id", required=True, help="Expected independent machine identifier")
    parser.add_argument("--bot", required=True, help="Unique name of an idle, disposable Bot")
    parser.add_argument("--require-tool-names", action="store_true",
                        help="Require an inspectable tool in the visible part of the activity sheet")
    parser.add_argument("--artifacts", type=Path, help="New directory for synthetic screenshots")
    args = parser.parse_args()
    device = Device(args.serial, args.artifacts)
    device.pair(args.machine_id)
    exercise(device, args.bot, args.require_tool_names)


if __name__ == "__main__":
    main()
