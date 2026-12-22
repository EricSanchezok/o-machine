# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Run the real Speech instrumentation on a disposable emulator. Read a test URI on stdin."""

import argparse
import re
import subprocess
import sys

PACKAGE = "dev.omachine.roamie.bridge.test"
INVITATION = "cache/speech-test-invitation"
REQUIRED = {
    "english_keywords", "mandarin_keywords", "end_to_output_meter_ms",
    "HANDS_FREE_attack_ms", "BARGE_IN_attack_ms", "onset_to_stop_us",
}


def run(serial):
    if not re.fullmatch(r"emulator-[0-9]{4,5}", serial):
        raise ValueError("Select a local Android emulator")

    def shell(*args, body=b"", timeout=15):
        # Never echo shell output or put the invitation in command arguments.
        return subprocess.run(
            ["adb", "-s", serial, "shell", "-T", *args], input=body,
            capture_output=True, check=True, timeout=timeout,
        ).stdout

    if shell("getprop", "ro.kernel.qemu").strip() != b"1":
        raise RuntimeError("This test requires an emulator")
    uri = sys.stdin.buffer.readline(16385).strip()
    if not re.fullmatch(rb"om://p/[^\s]{1,16376}", uri):
        raise ValueError("Expected one short-lived test invitation on stdin")
    shell("run-as", PACKAGE, "mkdir", "-p", "cache")
    try:
        if shell("run-as", PACKAGE, "tee", INVITATION, body=uri) != uri:
            raise RuntimeError("Unable to stage the test invitation")
        result = shell(
            "am", "instrument", "-w", "-e", "requireSpeech", "1", "-e", "class",
            "dev.omachine.roamie.bridge.SpeechConversationTest",
            PACKAGE + "/androidx.test.runner.AndroidJUnitRunner", timeout=140,
        ).decode(errors="replace")
    finally:
        shell("run-as", PACKAGE, "rm", "-f", INVITATION)

    # Some runner versions report an unmet assumption as a successful test.
    metrics = dict(re.findall(r"speech ([A-Za-z_0-9]+)=(\d+)", result))
    if "OK (1 test)" not in result or not REQUIRED.issubset(metrics):
        raise RuntimeError("Speech conversation did not finish all recognition and interruption checks")
    for name in sorted(REQUIRED):
        print(name, metrics[name], sep="=")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", required=True)
    run(parser.parse_args().serial)
