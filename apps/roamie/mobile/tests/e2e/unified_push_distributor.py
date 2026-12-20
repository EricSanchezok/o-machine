# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Loopback Web Push receiver for the Android distributor test APK only."""

import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import re
import subprocess


PACKAGE = "dev.omachine.roamie.notifications.test"
INJECT = f"{PACKAGE}/dev.omachine.roamie.probe.Inject"
ROUTE = re.compile(r"/push/(emulator-[0-9]{4,5})/([a-f0-9-]{36})")


def send(device, *command, body=None):
    return subprocess.run(
        ["adb", "-s", device, "shell", "-T", *command],
        input=body, capture_output=True, timeout=4, check=True,
    ).stdout


def receiver(devices):
    class Distributor(BaseHTTPRequestHandler):
        def log_message(self, *_):
            # The path is a private subscription.
            pass

        def do_POST(self):
            match = ROUTE.fullmatch(self.path)
            size = self.headers.get("Content-Length", "")
            if (not match or match[1] not in devices
                    or self.headers.get("Content-Encoding") != "aes128gcm"
                    or not re.fullmatch(r"[0-9]{1,4}", size) or not 80 < int(size) <= 8156):
                self.send_error(400)
                return
            device, route = match.groups()
            try:
                self.connection.settimeout(3)
                wire = self.rfile.read(int(size))
                if len(wire) != int(size):
                    self.send_error(400)
                    return
                send(device, "run-as", PACKAGE, "sh", "-c", "'cat > files/wire'",
                     body=route.encode("ascii") + wire)
                status = send(device, "am", "broadcast", "-n", INJECT)
                code = 201 if b"result=201" in status else 410
            except (OSError, subprocess.SubprocessError):
                code = 503
            self.send_response(code)
            self.end_headers()
            print(f"{device} encrypted submission HTTP {code}", flush=True)

    return Distributor


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("devices", nargs="+")
    devices = parser.parse_args().devices
    for device in devices:
        if not re.fullmatch(r"emulator-[0-9]{4,5}", device):
            parser.error("Use an explicit Android emulator serial")
        result = send(device, "am", "broadcast", "-f", "0x20", "-n", INJECT, "--es", "device", device)
        if b"result=200" not in result:
            parser.error("Install the distributor test APK before starting the receiver")
        send(device, "run-as", PACKAGE, "mkdir", "-p", "files")
    with HTTPServer(("127.0.0.1", 49374), receiver(devices)) as server:
        print(f"Ready for {len(devices)} Android emulators", flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
