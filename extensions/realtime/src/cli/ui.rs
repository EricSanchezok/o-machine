// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, width-injectable terminal presentation formatters for `om-realtime`, built exclusively on
//! [`host::theme`] for full visual parity with O-Machine's core `om` CLI.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, error_badge, muted, render_header, render_kv_table_for_width,
    render_table_for_width, success_badge, truncate_single_line, warning_badge,
};

use crate::contract::{
    CLOCK_SKEW_WARN_THRESHOLD_MS, RealtimeConfigTestReport, RealtimeDispatchCreateResponse,
    RealtimeDispatchDeleteResponse, RealtimeDispatchListResponse, RealtimeFloorLease,
    RealtimeFloorResponse, RealtimeFloorState, RealtimeJoinOffer, RealtimeParticipantKickResponse,
    RealtimeSessionCloseResponse, RealtimeSessionGetResponse, RealtimeSessionListResponse,
    RealtimeSessionOpenResponse, RealtimeSessionRecord, RealtimeSessionSendDataResponse,
    RealtimeSessionStatus, RealtimeSessionUpdateResponse, RealtimeStatusReport,
    RealtimeTrackMuteResponse,
};

/// Formats a Unix epoch millisecond timestamp as `"YYYY-MM-DD HH:MM:SS UTC"`.
#[must_use]
pub fn format_utc_datetime(unix_ms: i64) -> String {
    let total_secs = unix_ms.div_euclid(1_000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Formats a `LiveKit` Meet custom join URL (`https://meet.livekit.io/custom?liveKitUrl=...&token=...`).
#[must_use]
pub fn build_livekit_meet_url(server_url: &str, token: &str) -> String {
    format!(
        "https://meet.livekit.io/custom?liveKitUrl={}&token={}",
        percent_encode_query(server_url),
        percent_encode_query(token),
    )
}

/// Renders `om realtime status`.
#[must_use]
pub fn render_status(
    report: &RealtimeStatusReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let configured = if report.configured {
        "ready"
    } else {
        "not_configured"
    };
    let last_reconcile = report
        .last_reconcile_at_ms
        .map_or_else(|| "never".to_owned(), format_utc_datetime);
    let mut rows = vec![
        (
            "Provider",
            format!(
                "{} · {configured} · rev {}",
                report.provider, report.config_revision
            ),
        ),
        (
            "Server URL",
            report
                .server_url
                .clone()
                .unwrap_or_else(|| "<unconfigured>".to_owned()),
        ),
        (
            "API URL",
            report
                .api_url
                .clone()
                .unwrap_or_else(|| "<derived from server_url>".to_owned()),
        ),
        (
            "Machine ID",
            report
                .machine_id
                .clone()
                .unwrap_or_else(|| "<pending>".to_owned()),
        ),
        (
            "Sessions",
            format!(
                "{} active · {} draining · {} tracked joins",
                report.active_sessions, report.draining_sessions, report.tracked_joins
            ),
        ),
        ("Last Reconcile", last_reconcile),
    ];
    if let Some(ref err) = report.last_reconcile_error {
        rows.push(("Reconcile Error", truncate_single_line(err, 96)));
    }
    format!(
        "{}\n{}",
        render_header("Realtime Status", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime doctor` including clock-skew warning and self-hosted SFU hardening checklist.
#[must_use]
pub fn render_doctor(
    report: &RealtimeConfigTestReport,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let status_badge = if report.ok {
        success_badge("OK", mode)
    } else {
        error_badge("FAILED", mode)
    };
    let skew_cell = match report.clock_skew_ms {
        Some(ms) if report.clock_skew_warning => {
            format!("{ms} ms (WARNING: |skew| > {CLOCK_SKEW_WARN_THRESHOLD_MS} ms)")
        }
        Some(ms) => format!("{ms} ms (healthy)"),
        None => "unavailable (no HTTP Date header)".to_owned(),
    };

    let rows = vec![
        (
            "Connectivity",
            if report.ok {
                "ok".to_owned()
            } else {
                "failed".to_owned()
            },
        ),
        ("Provider", report.provider.to_string()),
        (
            "Server URL",
            if report.server_url.is_empty() {
                "<unset>".to_owned()
            } else {
                report.server_url.clone()
            },
        ),
        (
            "API URL",
            if report.api_url.is_empty() {
                "<unset>".to_owned()
            } else {
                report.api_url.clone()
            },
        ),
        ("Live Rooms", report.live_rooms.to_string()),
        ("Latency", format!("{} ms", report.latency_ms)),
        ("Clock Skew", skew_cell),
        ("Detail", report.message.clone()),
    ];

    let mut out = format!(
        "{}  {status_badge}\n{}",
        render_header("Realtime Doctor", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    );

    if report.clock_skew_warning {
        let _ = write!(
            &mut out,
            "\n\n{} Host-to-SFU clock skew exceeds {} ms. Synchronize NTP/chrony immediately to avoid JWT nbf 401 rejections.",
            warning_badge("CLOCK SKEW", mode),
            CLOCK_SKEW_WARN_THRESHOLD_MS
        );
    }

    let _ = write!(
        &mut out,
        "\n\n{}\n  • SFU config: set `room.auto_create: false` so uncreated room joins are rejected\n  • Self-hosted Docker: use `network_mode: host` (never publish 10k UDP ports via Docker userland proxy)\n  • Firewall & kernel: allow UDP 50000-60000 + TCP 7881 (ICE/TCP) and raise `net.core.rmem_max=16777216`\n  • TURN SSRF defense: block RFC1918/link-local/169.254.169.254 egress on self-hosted TURN\n  • Connection test: https://livekit.io/connection-test",
        accent("Deployment Checklist", mode)
    );
    out
}

/// Renders `om realtime demo` with clickable `LiveKit` Meet URL, Connection Test URL, and cleanup hint.
#[must_use]
pub fn render_demo(
    resp: &RealtimeSessionOpenResponse,
    show_token: bool,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header("Realtime Demo Session", mode);
    let mut rows = vec![
        ("Session ID", resp.session.session_id.clone()),
        ("Room", resp.session.room.clone()),
        ("Server URL", resp.session.server_url.clone()),
        ("Floor", format_floor_compact(&resp.session.floor)),
        (
            "Max Duration",
            format!("{}s", resp.session.max_duration_secs),
        ),
    ];

    if let Some(ref offer) = resp.join_offer {
        rows.push(("Participant", offer.participant_identity.clone()));
        rows.push(("Role", offer.role.to_string()));
        rows.push(("Token Expires", format_utc_datetime(offer.expires_at_ms)));
        if show_token {
            rows.push(("Token", offer.token.clone()));
        } else {
            rows.push((
                "Token",
                "<hidden; pass --show-token or --json to print raw JWT>".to_owned(),
            ));
        }
    }

    let _ = write!(
        &mut out,
        "\n{}",
        render_kv_table_for_width(&rows, mode, max_width)
    );

    if let Some(ref offer) = resp.join_offer {
        let meet_url = if show_token {
            build_livekit_meet_url(&offer.url, &offer.token)
        } else {
            format!(
                "https://meet.livekit.io/custom?liveKitUrl={}&token=<pass --show-token>",
                percent_encode_query(&offer.url)
            )
        };
        let _ = write!(
            &mut out,
            "\n\n{}\n  • LiveKit Meet: {meet_url}\n  • Network Test: https://livekit.io/connection-test\n  • Inspect Live: om realtime inspect {} --live\n  • Close Room:   om realtime session close {}",
            accent("Quick Links", mode),
            resp.session.session_id,
            resp.session.session_id
        );
    }
    out
}

/// Renders `om realtime session open`.
#[must_use]
pub fn render_session_open(
    resp: &RealtimeSessionOpenResponse,
    show_token: bool,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.reused {
        warning_badge("REUSED", mode)
    } else {
        success_badge("OPENED", mode)
    };
    let mut out = format!("{}  {badge}\n", render_header("Realtime Session", mode));
    out.push_str(&render_session_summary_kv(&resp.session, mode, max_width));
    if let Some(ref offer) = resp.join_offer {
        out.push_str("\n\n");
        out.push_str(&render_join_offer(offer, show_token, mode, max_width));
    }
    if !resp.dispatches.is_empty() {
        let headers = ["Dispatch ID", "Agent Name", "Metadata"];
        let rows: Vec<Vec<String>> = resp
            .dispatches
            .iter()
            .map(|d| {
                vec![
                    d.dispatch_id.clone(),
                    d.agent_name.clone(),
                    truncate_single_line(&d.metadata, 48),
                ]
            })
            .collect();
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            accent("Agent Dispatches", mode),
            render_table_for_width(&headers, &rows, &[0], mode, max_width)
        );
    }
    out
}

/// Renders a [`RealtimeJoinOffer`] (`session join` or `session refresh-token`).
#[must_use]
pub fn render_join_offer(
    offer: &RealtimeJoinOffer,
    show_token: bool,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let token_cell = if show_token {
        offer.token.clone()
    } else {
        "<hidden; pass --show-token or --json>".to_owned()
    };
    let rows = vec![
        ("Transport", offer.transport.to_string()),
        ("Server URL", offer.url.clone()),
        ("Session ID", offer.session_id.clone()),
        ("Room", offer.room.clone()),
        ("Identity", offer.participant_identity.clone()),
        ("Role", offer.role.to_string()),
        ("Expires", format_utc_datetime(offer.expires_at_ms)),
        ("Floor", format_floor_compact(&offer.floor)),
        (
            "DataChannels",
            format!(
                "{} (<= {} B) · {} (<= {} B)",
                offer.data_channels.reliable_topic,
                offer.data_channels.max_reliable_bytes,
                offer.data_channels.lossy_topic,
                offer.data_channels.max_lossy_bytes,
            ),
        ),
        ("Token", token_cell),
    ];
    format!(
        "{}\n{}",
        render_header("Join Offer", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime session list`.
#[must_use]
pub fn render_session_list(
    resp: &RealtimeSessionListResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header("Realtime Sessions", mode);
    if resp.sessions.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No matching realtime sessions.", mode)
        );
        return out;
    }
    let headers = [
        "Session ID",
        "Kind",
        "Status",
        "Owner",
        "Resource",
        "Floor",
        "Joins",
        "Title",
    ];
    let rows: Vec<Vec<String>> = resp
        .sessions
        .iter()
        .map(|s| {
            vec![
                s.session_id.clone(),
                s.kind.to_string(),
                s.status.to_string(),
                s.owner_source_id.to_string(),
                s.resource_key.clone().unwrap_or_else(|| "-".to_owned()),
                format!("{}#{}", s.floor.state, s.floor.lease_epoch),
                s.joins.len().to_string(),
                s.title
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |t| truncate_single_line(t, 32)),
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}",
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    );
    out
}

/// Renders `om realtime session get` and `om realtime inspect`.
#[must_use]
pub fn render_session_get(
    resp: &RealtimeSessionGetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = format!(
        "{}\n{}",
        render_header("Realtime Session Detail", mode),
        render_session_summary_kv(&resp.session, mode, max_width)
    );

    if !resp.session.joins.is_empty() {
        let headers = [
            "Participant Identity",
            "Owner",
            "Role",
            "Permissions",
            "Joined",
        ];
        let rows: Vec<Vec<String>> = resp
            .session
            .joins
            .values()
            .map(|j| {
                let perms = format!(
                    "sub:{} pub:{} data:{}{}",
                    yn(j.permissions.can_subscribe),
                    yn(j.permissions.can_publish),
                    yn(j.permissions.can_publish_data),
                    if j.permissions.is_agent { " agent" } else { "" }
                );
                vec![
                    j.participant_identity.clone(),
                    j.owner_source_id.to_string(),
                    j.role.to_string(),
                    perms,
                    format_utc_datetime(j.joined_at_ms),
                ]
            })
            .collect();
        let _ = write!(
            &mut out,
            "\n\n{}\n{}",
            accent("Tracked Joins", mode),
            render_table_for_width(&headers, &rows, &[0], mode, max_width)
        );
    }

    if let Some(ref live) = resp.live_participants {
        let _ = write!(&mut out, "\n\n{}", accent("Live SFU Participants", mode));
        if live.is_empty() {
            let _ = write!(
                &mut out,
                "\n{}",
                muted("No participants currently connected on SFU.", mode)
            );
        } else {
            let headers = ["Identity", "State", "Kind", "Name", "Tracks"];
            let rows: Vec<Vec<String>> = live
                .iter()
                .map(|p| {
                    let tracks_desc = if p.tracks.is_empty() {
                        "-".to_owned()
                    } else {
                        p.tracks
                            .iter()
                            .map(|t| {
                                let dim = match (t.width, t.height) {
                                    (Some(w), Some(h)) => format!(" {w}x{h}"),
                                    _ => String::new(),
                                };
                                let mute = if t.muted { " [muted]" } else { "" };
                                format!("{}({}/{}{dim}{mute})", t.sid, t.kind, t.source)
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    vec![
                        p.identity.clone(),
                        p.state.clone(),
                        p.kind.clone(),
                        if p.name.is_empty() {
                            "-".to_owned()
                        } else {
                            p.name.clone()
                        },
                        tracks_desc,
                    ]
                })
                .collect();
            let _ = write!(
                &mut out,
                "\n{}",
                render_table_for_width(&headers, &rows, &[0], mode, max_width)
            );
        }
    }

    out
}

/// Renders `om realtime session update`.
#[must_use]
pub fn render_session_update(
    resp: &RealtimeSessionUpdateResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    format!(
        "{}  {}\n{}",
        render_header("Realtime Session Updated", mode),
        success_badge("UPDATED", mode),
        render_session_summary_kv(&resp.session, mode, max_width)
    )
}

/// Renders `om realtime session close`.
#[must_use]
pub fn render_session_close(
    resp: &RealtimeSessionCloseResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.closed_now {
        success_badge("CLOSED", mode)
    } else {
        muted("ALREADY CLOSED", mode)
    };
    format!(
        "{}  {badge}\n{}",
        render_header("Realtime Session Close", mode),
        render_session_summary_kv(&resp.session, mode, max_width)
    )
}

/// Renders `om realtime session send-data`.
#[must_use]
pub fn render_send_data(
    resp: &RealtimeSessionSendDataResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Bytes Sent", format!("{} B", resp.bytes_sent)),
    ];
    format!(
        "{}  {}\n{}",
        render_header("Realtime Send Data", mode),
        success_badge("SENT", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime track mute`.
#[must_use]
pub fn render_track_mute(
    resp: &RealtimeTrackMuteResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Track SID", resp.track.sid.clone()),
        (
            "Kind / Source",
            format!("{} / {}", resp.track.kind, resp.track.source),
        ),
        ("Muted", resp.track.muted.to_string()),
    ];
    format!(
        "{}  {}\n{}",
        render_header("Realtime Track Mute", mode),
        success_badge("OK", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime participant kick`.
#[must_use]
pub fn render_kick(
    resp: &RealtimeParticipantKickResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let evicted = if resp.evicted_identities.is_empty() {
        "none".to_owned()
    } else {
        resp.evicted_identities.join(", ")
    };
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Evicted", evicted),
        (
            "Revoke Cutoff",
            format_utc_datetime(resp.revoke_token_ts_ms),
        ),
        ("Floor", format_floor_compact(&resp.floor)),
    ];
    format!(
        "{}  {}\n{}",
        render_header("Participant Evicted", mode),
        success_badge("EVICTED", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime floor {acquire, renew, release}`.
#[must_use]
pub fn render_floor(
    title: &str,
    resp: &RealtimeFloorResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("State", resp.floor.state.to_string()),
        ("Lease Epoch", resp.floor.lease_epoch.to_string()),
        ("Default State", resp.floor.default_state.to_string()),
        (
            "Holder Identity",
            resp.floor
                .holder_participant_identity
                .clone()
                .unwrap_or_else(|| "-".to_owned()),
        ),
        (
            "Holder Source",
            resp.floor
                .holder_source_id
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string),
        ),
        (
            "Expires",
            resp.floor
                .expires_at_ms
                .map_or_else(|| "-".to_owned(), format_utc_datetime),
        ),
    ];
    format!(
        "{}\n{}",
        render_header(title, mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime dispatch create`.
#[must_use]
pub fn render_dispatch_create(
    resp: &RealtimeDispatchCreateResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Dispatch ID", resp.dispatch.dispatch_id.clone()),
        ("Agent Name", resp.dispatch.agent_name.clone()),
        ("Room", resp.dispatch.room.clone()),
        (
            "Metadata",
            truncate_single_line(&resp.dispatch.metadata, 64),
        ),
    ];
    format!(
        "{}  {}\n{}",
        render_header("Agent Dispatch Created", mode),
        success_badge("DISPATCHED", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime dispatch list`.
#[must_use]
pub fn render_dispatch_list(
    resp: &RealtimeDispatchListResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = render_header("Agent Dispatches", mode);
    if resp.dispatches.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No active agent dispatches for this session.", mode)
        );
        return out;
    }
    let headers = ["Dispatch ID", "Agent Name", "Room", "Metadata"];
    let rows: Vec<Vec<String>> = resp
        .dispatches
        .iter()
        .map(|d| {
            vec![
                d.dispatch_id.clone(),
                d.agent_name.clone(),
                d.room.clone(),
                truncate_single_line(&d.metadata, 48),
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}",
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    );
    out
}

/// Renders `om realtime dispatch delete`.
#[must_use]
pub fn render_dispatch_delete(
    resp: &RealtimeDispatchDeleteResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Dispatch ID", resp.dispatch.dispatch_id.clone()),
        ("Agent Name", resp.dispatch.agent_name.clone()),
    ];
    format!(
        "{}  {}\n{}",
        render_header("Agent Dispatch Deleted", mode),
        success_badge("DELETED", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders one snapshot frame for `om realtime watch`.
#[must_use]
pub fn render_watch_snapshot(
    status: &RealtimeStatusReport,
    sessions: &RealtimeSessionListResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let summary = format!(
        "provider={} configured={} active={} draining={} joins={}",
        status.provider,
        status.configured,
        status.active_sessions,
        status.draining_sessions,
        status.tracked_joins,
    );
    format!(
        "{}\n{}\n\n{}",
        render_header("Realtime Watch", mode),
        muted(&summary, mode),
        render_session_list(sessions, mode, max_width)
    )
}

fn render_session_summary_kv(
    session: &RealtimeSessionRecord,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut rows = vec![
        ("Session ID", session.session_id.clone()),
        ("Room", session.room.clone()),
        (
            "Kind / Status",
            format!("{} · {}", session.kind, session.status),
        ),
        ("Owner", session.owner_source_id.to_string()),
        ("Server URL", session.server_url.clone()),
        ("Cluster", session.cluster_fingerprint.clone()),
        ("Floor", format_floor_compact(&session.floor)),
        (
            "Lifecycle",
            format!(
                "max {}s · close_when_owner_leaves={}",
                session.max_duration_secs, session.close_when_owner_leaves
            ),
        ),
        ("Created", format_utc_datetime(session.created_at_ms)),
    ];
    if let Some(ref title) = session.title {
        rows.insert(3, ("Title", title.clone()));
    }
    if let Some(ref rk) = session.resource_key {
        rows.insert(4, ("Resource Key", rk.clone()));
    }
    if session.status == RealtimeSessionStatus::Closed {
        if let Some(closed_at) = session.closed_at_ms {
            rows.push(("Closed", format_utc_datetime(closed_at)));
        }
        if let Some(reason) = session.close_reason {
            rows.push(("Close Reason", format!("{reason:?}")));
        }
    }
    render_kv_table_for_width(&rows, mode, max_width)
}

fn format_floor_compact(floor: &RealtimeFloorLease) -> String {
    match floor.state {
        RealtimeFloorState::HumanOwned => {
            let holder = floor
                .holder_participant_identity
                .as_deref()
                .unwrap_or("unknown");
            format!("human_owned (epoch {}, holder={holder})", floor.lease_epoch)
        }
        other => format!(
            "{other} (epoch {}, default={})",
            floor.lease_epoch, floor.default_state
        ),
    }
}

const fn yn(b: bool) -> &'static str {
    if b { "Y" } else { "N" }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Howard Hinnant's civil-from-days algorithm (UTC, zero external chrono dependency).
#[allow(clippy::cast_possible_truncation)]
const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned();
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.cast_signed() + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
