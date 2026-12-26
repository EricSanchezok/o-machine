# Changelog

All notable changes to O-Machine are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]






## [v0.1.8] - 2026-12-26

### Fixes

- **homie**: follow the selected extension instance for live updates (`a4b7d4d`)
- **roamie**: keep channel reading stable and simplify device settings (`0d5c722`)
- **homie**: scope extension instances and keep diagnostics behind details (`353b41c`)
- **homie**: isolate pairing state, preserve permissions and deliver live signals (`2489f90`)
- **roamie**: keep playback, routing and capture scoped to the current call (`b4b9a7e`)
- **kernel**: align progress and retry guidance with available actions (`1abcd1f`)
- **roamie**: keep hands-free replies audible through pauses and route changes (`3132601`)
- **kernel**: keep progress updates selective without cutting verification short (`b2d5a77`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.7...v0.1.8
## [v0.1.7] - 2026-12-25

### Features

- **roamie**: support single-ABI Android release override via OMACHINE_ROAMIE_ANDROID_ABI (`d1d8f20`)
- **location**: add foreground location from paired Roamie phones (`37ffc52`)
- **memory**: raise extension slot quota to 16 KiB and add peer_profiles & model CRUD (`297b311`)

### Fixes

- **ci**: paginate PR files when detecting Dockerfile changes (`d86e2e3`)
- **roamie**: close location signal race, prune test-only helpers, and harden tests (`9527d3d`)
- **homie**: eliminate runtime/test races and prune brittle tests (`13cf8c1`)
- **gateway**: align ext.install and large upload timeouts and harden core/server/cli tests (`055c428`)
- **location**: refresh iOS fallback age, preserve rollover visibility, and align FFI docs (`8c55087`)
- **location**: resolve clock skew, watch lifecycle, native sensors, and surface defects (`25366be`)
- **memory**: negotiate 16k slot quota, guard compilation with revision CAS, and harden model sync (`a54e982`)
- **roamie**: keep hands-free calls listening across turns (`52fa71b`)
- **location**: distinguish precise access from a coarse observation (`c238c6f`)

### Other Changes

- **release**: optimize CI/release DAG, Docker base layers, and caching (`75a9c31`)
- **extensions**: harden flaky timing/races and prune redundant assertions across all extensions (`38a7783`)
- **memory**: drop unused upsert_mental_model and set_host_slot_quota (`7a90da7`)
- **roamie**: harden hands-free voice ownership, state, and native parity (`3dfb2d3`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.6...v0.1.7
## [v0.1.6] - 2026-12-24

### Features

- **ui**: draw and explore native visual answers in Homie and Roamie (`cdc241f`)
- **ui**: delegate visual answers with a session-scoped visualize skill (`57891f7`)
- **ui**: deliver interactive answers to Homie and Roamie (`d18b394`)
- **todo**: bind task completions to a reviewed item and revision (`100fb3a`)

### Fixes

- **ui**: meter calculations and preserve interactive answers across reconnects (`721cd5f`)
- **media**: bound still decoding and preserve original exports across clients (`4257eea`)
- **media**: render camera stills across previews and model inputs (`9b66d15`)

### Other Changes

- showcase Homie, Roamie and distributed extensions on the homepage (`abc9c78`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.5...v0.1.6
## [v0.1.5] - 2026-12-23

### Features

- **homie**: browse and reuse paired conversation attachments with session-bound previews (`d51e291`)
- **roamie**: browse, locate and reuse confirmed files from the conversation library (`2215937`)
- **roamie**: index confirmed attachments by paired conversation and source position (`f88ba69`)
- **media**: negotiate private image renditions and isolate the mobile cache (`81a66a5`)
- **gateway**: stream verified originals and resume interrupted downloads without replay (`48621a5`)

### Fixes

- **roamie**: keep displayed photos and their strip attached through network changes (`34d9b6c`)
- **roamie**: animate adjacent photo buttons without replaying settled swipes (`e855af8`)
- **roamie**: follow bounded list measurement progress when locating a message (`6d9c31f`)
- **roamie**: use consistent file labels and bind automatic previews to their session (`126b6e4`)
- **homie**: bind staged thumbnails to verified uploads and honor declared file types (`0fdc521`)
- **browser**: recheck the tab location before answering a dialog (`4a49776`)
- **roamie**: scope message lookup and file selection to the retained conversation (`893a118`)
- **roamie**: keep library results mounted and retry album continuations at the failed cursor (`e6c84c8`)
- **roamie**: separate photo requests from layout and retry the failed viewer independently (`73c53a6`)
- **roamie**: share export type decisions and scope temporary originals to native readers (`b74992b`)
- **homie**: reconcile staged files across drafts and reject excess batches without eviction (`bfec805`)
- **homie**: continue photo navigation across pages and retain history on reconnect (`0f06b4f`)
- **homie**: bind media actions to the displayed session and preserve library state on blur (`a0da5a2`)
- **homie**: coalesce preview reads and isolate original grants by session (`f2decb6`)
- **homie**: separate blob authorization and stream verified native files outside cache eviction (`1db00df`)
- **roamie**: bound new drafts in core and isolate local library indexing (`e0dcbad`)
- **roamie**: keep cache cleanup available under disk pressure and verify local photo sources (`ac49a01`)
- **media**: bound raster decoding and cache verified preview outcomes (`42a0013`)
- **gateway**: verify response headers before buffering and recover interrupted blob reads (`827a3fa`)
- **roamie**: show cold previews early and continue albums across library pages (`af751af`)
- **media**: respect download progress and preserve pairings through proxy failures (`b1b0959`)
- **roamie**: retain visible photo surfaces through page turns and delayed decodes (`27b5d71`)
- **roamie**: keep photo previews stable across streaming and reconnects (`e9fd042`)
- **browser**: preserve input uncertainty and reconcile tabs after cancellation (`1674587`)
- **mcp**: keep authenticated HTTP redirects on the configured origin (`61e2014`)
- **roamie**: keep replies at the live edge and load visible photo previews (`335897e`)
- **mcp**: negotiate a legacy session when an HTTP gateway rejects discovery (`8565a22`)
- **browser**: dispatch each click once and stop on uncertain input (`4ee6b6e`)
- **roamie-mobile**: harden voice recorder gestures, notification state, call captions, and naming (`e42b694`)
- **roamie-native**: fix Android/iOS audio routes, presence cover, voice races, and notification consent (`159eee3`)
- **roamie-core**: harden SpeechReading state, phrase boundaries, VAD cleanup, and push recovery (`4dcbc35`)
- **speech**: harden waiting stream lifecycle, voice pinning, and streaming names (`5fff3b4`)
- **roamie**: preserve visible windows and recover notification enrollment (`ba46a99`)

### Other Changes

- **apps**: prune obsolete Homie/Roamie tests, dead Iroh branch, and presign flake (`edf0828`)
- test(core,extensions): prune redundant, obsolete, and dead-harness tests (`e1fd515`)
- **roamie**: isolate registration denial from concurrent push presence checks (`e4f7e8f`)
- Keep the latest voice caption visible in small windows and across collapse (`cd978a3`)
- Prevent unexpected speaker playback after losing a call device and honor delayed microphone cancellation (`268928f`)
- Keep short answers across the transition from playback to listening (`3091b4d`)
- Recover notification setup deadlines after the mobile process restarts (`667ff26`)
- Restore focused conversations on a rapid return from Android Overview (`0cf5343`)
- Keep Android audio routing off the main thread and honor hangup during startup (`ed41d1e`)
- Keep Android task restoration and notification taps in step with window visibility (`6730092`)
- Stream bounded Speech audio to Roamie over negotiated Control pulls (`36373d3`)
- Keep Roamie voice calls alive across noise and preserve capped recordings (`4fadd2b`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.4...v0.1.5
## [v0.1.4] - 2026-12-22

### Features

- **release**: wire official Roamie push distribution, Android signing, push-relay container, stdio MCP runtimes, and speech fixes (`d81cf92`)
- **speech**: configure recognition and synthesis independently across clients (`1c53cde`)

### Other Changes

- link the O-Machine paper and citations to arXiv (#38) (`d434108`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.3...v0.1.4
## [v0.1.3] - 2026-12-22

### Features

- **roamie, speech, push**: add the Roamie mobile companion (`apps/roamie`) with shared `speech@1.0` (`om-ext-speech`) and `push@1.0` (`om-ext-push`) extensions, standalone `roamie-push-relay` binary, Android release APK, and iOS XCFramework release bundle (#31) (`e06ae4f`)
- **messages**: carry versioned message presentations across `proto`, `storage`, `kernel`, `gateway`, and `sdk` with per-reader format negotiation, unified Signal projection, cancel-safe asset pinning, bounded client downloads, and SQLite recovery (Spec 0055, ADR 0080) (`c7f3272`)
- **transport**: add optional Iroh 1.7 QUIC NAT-traversal transport (`OMACHINE_IROH_ENABLED`) with direct/relay dialing, pairing profile support, and failover hardening (ADR 0055) (`ea55716`, `aaad9bd`, `280efa8`, `0e1c3ce`)

### Fixes

- **mcp**: auto-negotiate MCP `2026-07-28` discovery and `2025-11-25` legacy initialize lifecycles (with strict-legacy stdio respawn), handle deferred 401/403 runtime and discovery challenges with generation-guarded teardown and Agent-Native diagnostics, append Google OAuth offline/consent parameters, union 403 `insufficient_scope` grants, detect public PKCE `client_id` rotation, and zeroize extracted refresh tokens (`02b3e3d`)
- **homie**: anchor Bot live elapsed timer on active turn (#30) (`cdd4cb6`) and publish routable pairing tickets with session-bound local media (`18013d8`)
- **embodied**: serialize control admission, recover failed dialogue deliveries, ignore replayed dialogue before updating pending speech, revoke suspended directives on halt during a Brain turn, keep notifications distinct across restarts, preserve active lease assignments, and allow fresh handoffs after actuation settles (`d8f3a4f`, `63e75ff`, `5355e35`, `df4df77`, `94e88f1`, `a3187ac`)
- **roamie**: align iOS FFI builds with `RoamieBindings.podspec`'s `IPHONEOS_DEPLOYMENT_TARGET` (`16.4`) across device and simulator targets (`3678dfb`)

### Release, Docs & Other Changes

- **release**: harden Roamie Android/iOS release builds (SHA-256-verified `cargo-ndk` v4.1.2, `setup-android@v4`, runner disk cleanup, pinned CMake, direct `build-ffi.mjs ios`) and extend `preflight` CI wait timeout to 20 minutes (`3788976`)
- **docs**: publish the O-Machine preprint as the preferred citation (#36) (`7c2b9f9`) and showcase distributed extensions on the homepage (#29) (`2a7557f`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.2...v0.1.3

## [v0.1.2] - 2026-12-19

### Features

- **homie**: add single-use device pairing ticket issuance, offline SVG QR code generation, and pending-ticket revocation directly from paired admin machines (`65183f5`)

### Fixes

- **scheduler, kernel, sdk, proto, homie**: harden `pending_coalesce` recovery & misfire enforcement, per-job locking & disconnect gating, structured `BeforeInfer` `turn_id` + `trigger_sources` tracking for concurrent Foreground trajectories and exact human-activity isolation, `TurnFinished` error clearing, atomic single-transaction run+job persistence, SQLite `v2 -> v3` migration with `0600` pre-migration hot backup and SQL-pushdown queries, and `Every` calendar phase alignment (#28) (`e3a9098`, `63fba10`)

### Other Changes

- **tests**: eliminate post-dispatch persistence race in `om-ext-scheduler` `scenario_3` (`3953bfb`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.1...v0.1.2

## [v0.1.1] - 2026-12-18

### Features

- **kernel, workspace**: add cooperative `InterruptPolicy::Detach` (`ExtensionFeature::CapabilityDetach` / `ctx.detach`) and unified four-tier priority ladder so `ws__exec` and `ws__proc(wait_ms)` hand work off to background cleanly on `Priority::High`/`Priority::Urgent` arrivals (`c2138c2`)
- **embodied**: support optional per-alert `cooldown_secs` override on `BodyEvent::Alert` (`79610b7`)
- **brand**: add O-Machine S2 brand icons and Homie tray/favicon assets (`18965c2`)
- **release**: add 4-platform Homie desktop installers and version lockstep to the automated release pipeline (`96ca691`)

### Fixes

- **mcp, oracle**: make MCP JSON Schema normalization lossless (preserving `anyOf`/`oneOf`/`allOf`, multi-type & nullable arrays, `additionalProperties` maps, tuples, non-string `enum`/`const`, untyped values, and RFC 6901 `$ref` pointers), adapt Google Gemini wire schemas via `parametersJsonSchema`, align kernel union diagnostics, and fix mixed `string | object` union parsing in `om-call` (`4059a90`)
- **release**: match tar-relative paths in Homie `.deb` verification (`8bd6e78`)

### Other Changes

- **docs**: redesign the O-Machine homepage, expand illustrations, and add software citation metadata (#25, #26) (`3219af4`, `de9f6fa`)
- **tests**: prune redundant tests and stabilize barriers, proxy/UDS staging, Homie, server, and CLI suites (`b8baad8`, `57a57f2`, `142e940`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0...v0.1.1

## [v0.1.0] - 2026-12-17

First formal `v0.1.0` stable release of O-Machine (`oms`, `om`, `oms-ext-ops`, all 8 official extensions, and Homie desktop/web companion), initiating forward backward-compatibility across `0.1.x` for persisted SQLite/state schemas, wire protocols (`om-ext/1`, HTTP/WS frames, Homie IPC), configuration/environment keys, CLI flags, and versioned extension contracts.

### Fixes

- **kernel, gateway, storage, server, sdk**: harden WebSocket keepalive prioritization and peer-close teardown, Bot pool activation/compaction/idempotency/closed-state invariants, foreground coalescing races, epoch-guarded remote tool/skill mounts, `snake_case` parameter validation suggestions, inference limiter daily-cap seeding, concurrent extension shutdown, Linux glibc arena defaults, and compile-time stable vs. pre-release `DEFAULT_REGISTRY_URL` (`d151510`)
- **memory**: default `reranker` to `disabled` and switch quantized INT8 ONNX sessions to `Level1`, harden Dreamer idle cooldown & failure backoff, mental-model budget convergence & `force_compile` republish, bounded observation clusters & prompt ceilings, durable conflict/entity progress, reranker soft-timeout degradation & `HotYieldGate` wakeup, backfill concurrency & `.part` sweeping, and `WarmObserver` terminal-bot suppression (`06785a4`)
- **scheduler**: surface unconfigured `UTC` fallback across status reports, CLI, Homie UI, and `<scheduler_context>`, gate timer dispatch behind connect + config sync + reconciliation, persist `Signal` delivery context across quiet-hours/coalesce/retry via SQLite migration v2, fix DST fall-back repeated-hour quiet boundaries, paginate `scheduler.export`, and enforce resume/CLI validation guards (`06785a4`)
- **ops**: harden `oms-ext-ops` CLI guard against short-flag clusters (`-a`, `-f`, `-o`, `-m`), `--out`, `--follow`, interactive/import subcommands, non-HTTP `--registry` paths, and `ext install` verification flags (`06785a4`)
- **workspace, embodied, mcp, browser**: pre-buffer `om-call` stdin before UDS connect, fix `--no-*` negation, bound `yield_ms`/`wait_ms`, reap untracked Unix grandchildren & stale spools, stage skill sync atomically, harden Cerebellum failover & 30s half-open circuit breaker, fix hysteresis commit & dialogue watermark advancement, add per-directive `ttl_secs` timer & Reverse-WS handshake caps, bound MCP discovery/resource timeouts & atomic `SetEnabled` persistence, and harden PinchTab CIDR parsing & wedged-child cleanup (`5656f89`)
- **homie**: replace ambiguous `mounted_groups` with `BotMountedScope`, preserve skills & workspace groups during policy patching, consolidate Bot thread streaming onto a single hot-swapping subscription, validate desktop shortcuts/autostart before persisting settings, prune unused Tauri window permissions, and fix web scheduler/project/config state races (`534625e`)

### Deploy, Skills & Governance

- **deploy, skills, docs**: add Linux glibc arena tuning, host `TZ` auto-detection, `--channel stable|edge`, and `stop_grace_period: 25s` to container/setup templates; align bundled `skills/` examples and `v0.1.0` stable install channel; adopt post-`v0.1.0` backward-compatibility rules in `AGENTS.md`, `docs/development.md`, and `repo-review` (`ad54ebe`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.8...v0.1.0

## [v0.1.0-alpha.8] - 2026-12-16

### Features

- **kernel**: overhaul Bot orchestration built-ins for agent-native ergonomics (ADR 0049) (`f20f5d6`)
- **embodied**: add single-option quiet and event-driven cruise continuation (ADR 0048) (`449c776`)
- **embodied**: add domain-agnostic body.activity sideband telemetry from SignalTopic::Stream (ADR 0047) (`30bf948`)
- **cli-bridge**: migrate om-call to per-process UDS, harden CliBridge lifecycle, and support multi-file body skills (`e1f7270`)
- **homie**: client image compression, eager streaming blob uploads, and send gate (`9ec04cc`)
- **homie**: quadrant-aware PetBubble wing placement and stack headroom polish (`abb5020`)
- **homie**: universal attachment preview/downloads, gateway UTF-8 text blobs, and blank-panel hardening (`054efab`)
- **homie**: upgrade Pet Bot indicators to 3D orbiting satellites with hover-pause name pills (`54792f5`)
- **homie**: redesign Foreground chat with borderless IM bubbles, quiet quotes, and hover timestamps (`478553c`)
- **homie**: polish todo@1.0 view with 5-state icons, history, export, and non-wrapping Badge (`1967495`)
- **homie**: add first-party embodied@1.0 L1 view and extension blob presign IPC (`2b45b2a`)
- **ops**: add host-managed self-administration extension and oms [self_ops] supervision (`6103a20`)
- **embodied**: emit non-halting directive_expired wakeup on stage ttl_secs expiry (`d2d328c`)
- **embodied**: add domain-agnostic 8-tick steady-state decision continuation (ADR 0044) (`f0434a7`)
- **embodied**: add BodyHandshake cerebellum_guidance prefix passthrough and ControlAck halt barrier (`d9f3ccd`)
- **embodied**: turn-scoped S1/S2 yield, emergency release parity, non-actuating tools, and 1-option short-circuit (`138a0ce`)

### Fixes

- **homie**: drive foreground Celebrate cue causally from StreamFrame::End (`92c218d`)
- **memory**: remediate PR #24 review blockers and sync spec 0016 (`0588c21`)
- **memory**: harden memory extension and core hook observability (`a067e9c`)
- **embodied**: retire expired directives silently on inactive bodies and clarify ttl_secs standby semantics (`76c3608`)
- **homie**: harden security boundaries, embodied views, and doc parity (`dec80e2`)
- **homie**: prevent active_count blip when TrajectoryBound arrives ahead of Ack (`403a95c`)
- **homie**: handle steady_state_continued and unknown embodied trace dispositions safely (`bfde04a`)
- **homie**: move assistant hover actions out of vertical flow and tighten stream cadence (`9bbc1f2`)
- **homie**: omit empty Dialog body and align embodied ConfirmDialog layout (`94206ab`)
- **kernel**: render multi-provider skill InterfaceRequirements as CNF one-of disjunctions (`d1898d3`)

### Other Changes

- refactor(kernel,homie): make bot post-turn finalization and compaction async (`203f61f`)
- **homie**: harden desktop runtime idle power, rolling logs, media presign refresh, and surface isolation (`0719f70`)
- feat(core,workspace,embodied): add CLI-first om-call bridge, group prerequisites, CliOnly surface, and inline blob_id passthrough (ADR 0046) (`e4b6488`)
- **embodied**: generalize per-question 1-option short-circuit in DecisionDriver for all decision protocols (`5609d0a`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.7...v0.1.0-alpha.8

## [v0.1.0-alpha.7] - 2026-12-13

### Features

- **cli**: add external agent skills, SHA-256 self-update, and drift notices (`59412e8`)
- **embodied**: add stdio CLI ergonomics, body.set_enabled, and vault secret_env (`11627ca`)
- **embodied**: upgrade embodied tool surface to agent-native laws (`f9b6b22`)
- **homie**: unify right-aligned user origins, auto-collapse, and file-type attachments (`ff37d4a`)
- **embodied**: add whisper channel framing and pre-commit dialogue watermark guard (`567b642`)
- **embodied**: add first-class decision protocols, discovery RPCs, and operator-owned routing (`3ed5259`)
- **homie**: redesign specialist Bot workbench with project tree, live stream, and Utility auto-naming (`992eb12`)
- **embodied**: add cross-frame cue merge, trajectory memory, and per-axis hysteresis (`e8189b7`)
- **embodied**: carry control revisions and admission outcomes across Body actions (`61216dd`)
- **homie**: unify destructive confirmation guardrails and add Scheduler L1 view (`2f63e79`)
- **homie**: refactor architecture hygiene and add MCP view with loopback OAuth (`a526edc`)
- **homie**: upgrade memory graph to High-DPI Canvas 2D constellation (`6a610c5`)
- **homie**: add zero-teleport docked anchor, multi-bubble card stack, 15s unread badge, GFM tables, and calm sidebar (`a214c52`)
- **homie**: redesign single-track message stream with tool traces, silent post-send, and tokenized markdown (`855f2ed`)
- **homie**: redesign minimalist 3-tier models center with kernel defaults and catalog pickers (`0805d8e`)
- **homie**: supervise workspace sidecar exits and productize extensions center (`860aa53`)
- **homie**: lock zero click outlines, fix symbol icons, and add dedicated Machines page (`d772c65`)
- **homie**: 108px resizable pet, macOS two-column control center, OMS telemetry/models, and L0/L1 extensions hub (`247106f`)
- **homie**: unify two-tier tactile materiality and redesign Pet bubble with Markdown and scrollable volume (`7ee7f22`)
- **homie**: make panel orb a live OS-synced toggle and eliminate message stream reload on panel open (`8d9f7e2`)
- **homie**: polish floating arc orbs, fixed zero-jump pet stage, macOS panel traffic lights, and fluid motion (`fd301c6`)
- **homie**: redesign interaction around 95% Pet-First companion model (`3d79222`)
- **homie**: replace capybara with 3D BoopFace companion, semantic cues, and 188-skin picker (`f449768`)
- **homie**: implement 2.5D felted capybara avatar, Turing scarf physics, and PetSurface (`e848038`)
- **homie**: add global gaze, edge-dock peek, pet-anchored panel, and Drop-to-Ask contracts (`8c4b31d`)
- **homie**: implement borderless icon-first Panel UI, dual skins, and 8-domain wiring (`a8f1e73`)
- **homie**: add extensible skin preference and frameless overlay panel chrome (`05fc935`)
- **homie**: implement 8-domain backend runtime, 0600 store, and desktop IPC (`7e3166d`)
- **homie**: scaffold single-entry web SPA with anti-drift design system and latest OSS stack (`91bb22e`)
- **homie**: scaffold Tauri 2.13 desktop host with vibrancy and official plugins (`816c82b`)
- **homie**: scaffold core crate, ts-rs v12 contracts, and UI gate (`f3c621d`)

### Fixes

- **homie**: align tool rows cleanly and remove redundant error dots and header warning (`66f0d1e`)
- **homie**: remove redundant stop button from Bot top bar (`611a530`)
- **homie**: remove distracting chat presence indicator from PanelTopBar (`8da6ddb`)
- **foreground**: deliver answers to the requesting channel and verify fresh results (`7699f5d`)
- **homie**: unminimize and raise occluded panel in one click (`16d0371`)
- **homie**: guard omitted empty wire arrays in scheduler/mcp and prune verbose copy (`1016f57`)
- **workspace**: align delegation prompt field to groups and clarify cross-node error (`620a591`)
- **gateway**: pin explicit aws-lc-rs TLS provider for wss client sessions (`60fa4fd`)
- **homie**: keep DND sleep visually honest, auto-wake on Pet chat, and stop restoring stale pet size (`6ee5301`)
- **homie**: reject send_message honestly when disconnected and log chat stream lifecycle (`716ca59`)
- **homie**: show immediate thinking capsule on send, surface stream errors in PetBubble, and guard Panel unread dismissal by focus (`4b76b86`)
- **homie**: eliminate streaming pet bubble flicker across WebKit, React, and Rust stream events (`88419e6`)
- **homie**: restore pet window visible on startup (`2807056`)
- **homie**: harden animations, 0Hz gaze pipeline, shared pointer primitive, and dual-window bundle split (`281dd79`)
- **homie**: eliminate gaze center snap-back and mid-pull antenna drag cancellation (`e9992a4`)
- **homie**: fix Tauri v2 event names, 3D roundness scale, tactile slider, and popover focus ring (`43a38e0`)
- **homie**: handle W3C chorded mouse buttons (buttons=16) and remove macOS click-through toggle (`c7cf309`)
- **homie**: scope drag cancellation per window, ignore synthetic gaze pointermove, and clear BoopFace hold lock (`bd3820b`)
- **homie**: move window drag and Pet click/hold arbitration to native 120Hz Rust OS cursor loop (`0a9eb35`)
- **homie**: fix macOS first-mouse, click-through race, panel focus toggle, and BoopFace pointer capture (`920711f`)
- **homie**: use frameless rounded panel chrome and pointer-captured macOS drag (`2b5ae34`)
- **homie**: launch Tauri CLI from desktop dir and fix before*Command cwd (`9c2b5cf`)
- **homie**: match top-bar icons to soft-solid Set B geometry (`e0bba46`)

### Other Changes

- fix(homie,gateway,ci): harden desktop security boundaries, fix review findings, and wire Homie CI (`4a1ba35`)
- polish(homie): fix Select overflow alignment and smooth Pet tray morph transition (`f55db09`)
- polish(homie): single-row icon-only pet attachments with hover filename tooltip (`d9e88db`)
- **homie**: decouple ephemeral Bot drafts with persisted input and unify native OS project pickers (`43d7d41`)
- **homie**: unify chronological Bot process blocks and demote archive view to sidebar footer (`716e4f5`)
- fix(gateway,homie,cli): UTF-8 blob filenames, OOXML MIME, Panel bubble suppression, macOS pet-tray IME, and zero-shift IM receipts (`c9e2977`)
- refactor(kernel,proto,embodied): harden embodied lifecycle, split monoliths, and align contracts (`6c0087e`)
- refactor(kernel,embodied): unify InterfaceRequirement, generic tool blobs, and fix embodied lifecycle bugs (`a3b84ca`)
- Show the selected body's directive settings when listing or attaching (`63b87d3`)
- Notify the previous owner of interrupted activities without replaying control (`f8287b4`)
- Check portable skill requirements against mounted capabilities and resolve bounded Body documents (`2df78b2`)
- Deliver attributed Body dialogue to the current lease without alert truncation (`9bd0da9`)
- Share identical Body manuals across concurrent connections and test dense decisions (`94035f8`)
- Synchronize discrete Body activity, frame-specific choices and grounded requests for help (`1af06c9`)
- **embodied**: define contextual discrete control and verification (`181357e`)
- **embodied**: define control ownership and decision provenance (`1227b21`)
- **scheduler**: flatten jobs create/update schemas and converge ops knobs (`1e86498`)
- **kernel**: flatten send/talk/spawn args to text+blobs and clean up prompts (`da14865`)
- keep local conversations local and return requested results (`0c28e3c`)
- **homie**: harden rust runtime, stabilize motion, decompose extensions, and sync docs (`54e243f`)
- fix(scheduler,server,kernel): support explicit null clears and validate extension descriptions (`aaa39dc`)
- **homie**: polish scheduler UI copy, local times, counts, and progressive disclosure (`d72073b`)
- **homie**: decouple pet into immutable body plus zero-flicker satellite windows (`5d93015`)
- homie(memory): add dedicated MemoryExtensionView and shared extension page primitives (`b3f2af3`)
- homie(extensions): display faithful extension metadata and remove frontend copy wrappers (`fc0732c`)
- proto(ext): surface self-declared extension description in ext.list and registration (`c296e13`)
- **homie**: replace fixed pet stage with anchor-locked tight envelope and body-scoped hit area (`7dac29a`)
- **homie**: update ADR 0029, Spec 0029, and README for Pet-First interaction (`b372939`)
- **homie**: sync ADR 0029, Spec 0029, and README with hardened architecture (`0890796`)
- **homie**: split runtime by domain, consolidate desktop state, and align naming symmetry (`12b7763`)
- **homie**: add real in-process GatewayServer integration suite (`b0cffee`)
- **homie**: mark ADR 0029 Accepted and Spec 0029 Implemented with evidence (`4a3ecf1`)
- **homie**: record ADR 0029, Spec 0029, and apps/homie layout (`3f89983`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.6...v0.1.0-alpha.7
## [v0.1.0-alpha.6] - 2026-12-11

### Features

- **oracle**: unify 4-slot ModelSlot routing, ReasoningEffort symmetry, and strict InferenceTarget (`b760343`)
- **evals**: add manual live E2E evaluation, telemetry, and visualization suite (`4d36d85`)
- **foreground**: complete Layer 5 ecosystem effects, multi-stream CLI, core fixes, and docs closure (ADR 0030) (`c1368fc`)
- **kernel**: implement Layer 4 TrajectoryCoordinator, multi-turn Gateway, and footprint enrichment (`3fb6c7f`)
- **kernel**: add Layer 3 two-tier semantic commutativity arbiter and Agent-Native prompts (`ac6db3a`)
- **kernel**: add Layer 2 speculative trajectory sandbox, side-effect staging, and unified run_turn cutover (`5952863`)
- **storage**: add Layer 1 versioned foreground commit ledger and pinned snapshots (`c1ce9a7`)
- **proto**: add Layer 0 concurrent foreground contracts, effect algebra, and arbiter config (`3809a57`)
- **experiments**: add extreme judge latency and compact-footprint cost boundary presets (`47582b7`)
- **experiments**: upgrade simulator to Pitman-Yor evolving resources and S^15 semantic judge (`623a54c`)
- **kernel**: add bidirectional same-channel reply_to and message ID visibility (`cc20b6b`)
- **experiments**: upgrade LHS ensemble and publication figures for Groups 1-3 (`c609811`)
- **experiments**: add parameterized discrete-event simulation suite (`36cd5d1`)
- **embodied**: align open_ai_chat naming, add TypeSafe SystemOne dialect, and skip empty-options Lobby ticks (#16) (`fde782e`)

### Fixes

- **kernel**: remove artificial arbiter and status_note max_tokens caps and relax footprint previews (`2145383`)
- **cli**: isolate concurrent same-source om ask replies by tracked turn send event IDs (`197f822`)
- **kernel**: drop Tier-1 channel write footprint from send so same-channel concurrent replies validate via Tier-2 (`f181419`)
- **experiments**: enforce Definition 1 at early barriers and realistic standalone modification work (`35b3a33`)
- **experiments**: harden discrete-event revision footprints, work conservation, and randomized ensemble (`72de211`)
- **release**: pass --repo explicitly in finalize-release job without checkout (`1991c1b`)

### Other Changes

- **kernel**: prune dead staged key, tighten trajectory footprint isolation, and mask internal recovery keys (`ca9e70b`)
- style(experiments): separate Figure 2a callouts and use symlog Y-axes in Figure 3 (`fc31745`)
- **experiments**: unify continuous probabilistic ReAct simulator with physical clock-time and USD billing (`aa42fbe`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.5...v0.1.0-alpha.6
## [v0.1.0-alpha.5] - 2026-12-10

### Fixes

- **mcp**: support --version/--help on oms-ext-mcp and drop ThinLTO bottleneck in release profile (`5c40699`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.4...v0.1.0-alpha.5
## [v0.1.0-alpha.4] - 2026-12-10

### Fixes

- **release**: update and verify Cargo.lock workspace versions in release-version.mjs (`1a7ac99`)

### Other Changes

- pin actionlint v1.7.12 with SHA-256 and pass explicit 1.98.1 toolchain input (`8d33933`)
- **release**: adopt multi-contributor release pipeline, channel isolation, and SLSA provenance (ADR 0029) (`f2f68d3`)

**Full Changelog**: https://github.com/EricSanchezok/o-machine/compare/v0.1.0-alpha.3...v0.1.0-alpha.4
## [v0.1.0-alpha.3] - 2026-12-09

### Features

- Shipped signed multi-platform binaries (`linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `windows-x86_64`), all 8 official hot-pluggable extensions (`mcp`, `workspace`, `memory`, `browser`, `scheduler`, `todo`, `realtime`, `embodied`), and public multi-arch GHCR container images (`o-machine-server`, `o-machine-workspace`, `o-machine-workspace:slim`, `o-machine-browser`).
- Added zero-domain public IP Auto-HTTPS (`--exposure ip-tls` via Let's Encrypt `shortlived` profile) and hardened cloud deployment/backup scripts (`deploy/setup.sh`, `deploy/backup.sh`).

### Fixes

- Fixed `sdk::registry::RegistryClient` redirect validation for GitHub Releases presigned HTTPS query URLs (`release-assets.githubusercontent.com`).
- Fixed live `om host doctor` provider/route/sidecar reporting, ANSI-styled table alignment (`comfy-table` `custom_styling`), zero-width PTY table rendering, and external sidecar config sync warnings.

**Full Changelog**: https://github.com/EricSanchezok/o-machine/commits/v0.1.0-alpha.3
