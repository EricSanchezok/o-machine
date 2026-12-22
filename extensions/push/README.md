# Mobile notification broker

The optional `push@1.0` service runs as a supervised extension. Its only clients are authenticated operators with Control access. A phone with a Data-only pairing can still receive live conversation events over the normal connection. The extension publishes no model capabilities.

## Operator setup

Build the two binaries with `cargo build -p om-ext-push --bins` and package the extension with the [bundle tool](../../scripts/build-extension-bundle.mjs). Install the bundle with `om ext install`. By default, `relay_origin` points at the official Roamie relay (`https://push.omachine.sanchezcloud.net`). To point at a self-hosted [relay](../../apps/push-relay/README.md) that serves a matching signed app, override `relay_origin` (or set it empty to disable remote delivery):

```sh
om ext config push test
om push status
# Optional: override for a self-hosted relay
om ext config push set relay_origin=https://relay.example
```

An empty origin disables delivery. The only allowed HTTP origins are numeric loopback addresses for local testing. These requests stay on the device even when a system proxy is configured. The health probe verifies the versioned relay response. It cannot establish provider approval or device reachability. The transport refuses redirects. Moving to another origin requires fresh enrollment. No provider key belongs in OMS.

## Control contract

Resolve the mounted namespace using the service catalog. The default instance uses `push`. The client library is available with default features disabled and `client` enabled. The `host` and `cli` features are independent.

| Action | Effect |
| --- | --- |
| `status` | Read relay origin, config revision and counts scoped to the caller's source. |
| `register` | Verify a route-specific send grant directly with the configured relay. Bind it to the authenticated source and the installation proof. A replacement names its predecessor. |
| `presence` | Update one installation's foreground lease using a monotonically increasing sequence. Older updates are ignored. A heartbeat cannot resume a suspended registration. |
| `update` | Change main reply preference, followed Bot IDs and an optional IANA quiet window for this installation. |
| `resolve` | Exchange an authenticated, unexpired receipt exactly once for a channel event ID or Bot ID. Recheck access and synchronize before navigation. |
| `remove` | Retire the registration, outstanding receipts and scoped credentials. The phone separately revokes its relay enrollment. |
| `test_config` | Probe the configured relay without submitting a notification. |

The `signal:push@1.0` change hint has no identifiers or payload fields. The [Control DTOs](src/contract.rs) and [relay DTOs](src/relay.rs) define the wire fields. Never paste an installation secret, platform token or send grant into a CLI argument or log.

## Storage and delivery

The extension's secret vault holds a route grant and a fresh encryption key. Scoped state stores a proof verifier, routing metadata and a bounded receipt ledger. A single supervised instance serializes local mutations. Up to 64 registrations and 64 recent deliveries per registration are retained. An expired or evicted receipt cannot open content.

The Control actor identifies a source. It cannot distinguish tokens sharing that source. Access requires a random installation proof private to a pairing instance. On revocation all registrations for the source pause. Loss of the fact stream or reconnection suspends delivery until a live authenticated client re-registers. The registration lease is at most seven days and must be shortened to the client's authorization and relay expiry. Foreground leases last 55 seconds.

After a failed registration write, a verified client can complete the same route without restarting the broker. Reloading configuration pauses registrations for other relay origins. A temporary provider outage leaves the registration available for future notifications. Only a retryable refusal schedules another attempt for the same delivery. The worker checks the stored UTC deadline after each wake and limits total waiting with a monotonic clock.

Only committed, visible replies for the original channel and activity for explicitly followed Bots are eligible. A turn ending does not prove a successful task. Quiet hours use local wall time with an inclusive start and exclusive end. No history scan generates a push. Explicit transient refusal gets at most three retries. An uncertain submission remains eligible for receipt resolution without resending. A new route rejects late responses for its predecessor.

Run `cargo test -p om-ext-push --all-features` for policy, message authentication, delivery transitions and a loopback OMS test with two tokens on the same source. See the [notification specification](../../docs/specs/0052-mobile-notifications.md) for platform acceptance.
