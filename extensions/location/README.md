# Location

[Location](../../docs/specs/0065-device-location.md) gives the main agent observations from paired phones. A phone can be somewhere other than its owner. A message from Homie can refer to either phone, including one that did not send the message.

Install the optional package with `om ext install omachine/location` on a release that includes it. Open [Roamie](../../apps/roamie/mobile/README.md) on the intended phone with Data and Control access. The first request for a current position can show the system permission sheet. An approximate grant stays approximate. The user can deny or change access in system settings. No app switch, location history service, push provider or background permission is required.

## What the agent sees

The [foreground context](src/host/projection.rs) reports the device count and each phone's ID, platform, message source and live access. A phone can allow a precise request (`live_fix: precise_allowed`) or only an approximate one (`live_fix: approximate_only`). In both cases, `last_observation` is an approximate reading or `null`.

The device ID stays stable across service restarts for the same pairing and source. A new pairing gets a new handle. Several phones may share a message source. The agent chooses the phone from the conversation or asks for clarification. The service never substitutes another device.

The `locate` tool accepts one listed `device`. A successful result includes the device, WGS 84 latitude and longitude, available precision, horizontal uncertainty in metres and UTC observation time. The reported uncertainty matters even under full system permission. The call waits at most 20 seconds. A missing fix, expired request or denied permission produces an error without coordinates.

The agent is asked to omit coordinates from replies unless requested. This guidance does not enforce redaction. A completed tool result can be retained in the machine's ordinary [conversation history](../../crates/kernel/src/foreground/trajectory.rs) and seen by other connected [Data sessions](../../crates/kernel/src/gateway/data.rs). Grant access only on machines where that sharing is appropriate. Revocation does not erase previous conversations.

## Phone connection

The [shared contract](src/contract.rs) is `location@1.0`. The [mobile session](../../apps/roamie/core/src/runtime/location.rs) uses the connected, supervised package and its actual mount ID. Ambiguous installations disable collection. The phone derives an opaque installation ID from the local pairing incarnation. The service derives the public handle from that ID and the authenticated source. It checks the full identity on every reply.

- `watch` advertises permission, an optional approximate sample carrying monotonic acquisition age (`observed_age_ms`), and an optional bounded hold duration (`wait_ms`, up to 25 seconds). The phone rounds to hundredths of a degree and includes grid uncertainty before transmission. The service anchors UTC timestamps on server time and keeps a brief rollover grace window across consecutive watches. A replacement watch retires any preceding request.
- `resolve` answers that request with a fresh fix (carrying monotonic `observed_age_ms` bounded by the request's elapsed server duration) or a failure. The [service](src/host/devices.rs) checks the authenticated source, installation, request, lifetime and observation age, consumes the single-use pending request immediately, and updates stored permission on grant or downgrade. Only an active requester can consume the answer.

The service keeps at most one coarse sample per installation in memory, with a 30-minute lifetime and a 16-device limit. Offline entries with no coarse observation and no live watch are evicted immediately so idle disconnects do not exhaust device slots. Losing foreground access stops new collection; a dated coarse observation remains visible until expiry. Reporting a denial clears that phone's sample. A token revocation clears devices for the affected source. The service discards all observations on disconnection.

## Verify delivery

Run `cargo test --locked -p om-ext-location --all-features` and `cargo test --locked --manifest-path apps/roamie/Cargo.toml -p o-machine-roamie-core --test integration runtime::location::`. The [gateway tests](tests/integration/main.rs) exercise device selection, replay and revocation. The [session tests](../../apps/roamie/core/tests/integration/runtime/location.rs) inspect the requests leaving Roamie.

For a live check, pair an installed app and a second client to a disposable model-backed OMS. Start without the package. Verify normal chat and no prompt. Install the packaged daemon, return to the foreground and ask for the phone's current position. Supply a synthetic fix through the OS, grant permission in the system sheet and compare the returned device, time and uncertainty with the fixture. Repeat from the second client and with two phones in different places. Check reduced accuracy, denial, locking, a network interruption and a new pairing. Keep only redacted outcomes as evidence.
