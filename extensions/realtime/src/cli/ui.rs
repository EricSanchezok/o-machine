// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure, width-injectable terminal presentation formatters for `om-realtime`, built exclusively on
//! [`host::theme`] and [`proto::time`] for full visual parity with O-Machine's core `om` CLI.

use std::fmt::Write as _;

use host::theme::{
    ColorMode, accent, error_badge, muted, render_header, render_kv_table_for_width,
    render_table_for_width, success_badge, truncate_single_line, warning_badge,
};
use proto::Value;
use proto::time::format_utc_rfc3339;

use crate::contract::{
    CLOCK_SKEW_WARN_THRESHOLD_MS, RealtimeConfigTestReport, RealtimeDispatchCreateResponse,
    RealtimeDispatchDeleteResponse, RealtimeDispatchListResponse, RealtimeDispatchSummary,
    RealtimeFloorLease, RealtimeFloorResponse, RealtimeFloorState, RealtimeJoinOffer,
    RealtimeParticipantKickResponse, RealtimeParticipantPermissions, RealtimeSessionCloseResponse,
    RealtimeSessionGetResponse, RealtimeSessionLeaveResponse, RealtimeSessionListResponse,
    RealtimeSessionOpenResponse, RealtimeSessionRecord, RealtimeSessionSendDataResponse,
    RealtimeSessionStatus, RealtimeSessionUpdateResponse, RealtimeStatusReport,
    RealtimeTrackMuteResponse,
};

/// Formats a Unix epoch millisecond timestamp as canonical RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`)
/// via [`proto::time::format_utc_rfc3339`].
#[must_use]
pub fn format_utc_datetime(unix_ms: i64) -> String {
    format_utc_rfc3339(unix_ms)
}

/// Formats a [`RealtimeSessionStatus`] with Unicode status glyphs when terminal color is enabled.
#[must_use]
pub const fn format_session_status_badge(
    status: RealtimeSessionStatus,
    mode: ColorMode,
) -> &'static str {
    match (status, mode) {
        (RealtimeSessionStatus::Active, ColorMode::Enabled) => "● active",
        (RealtimeSessionStatus::Draining, ColorMode::Enabled) => "▲ draining",
        (RealtimeSessionStatus::Closed, ColorMode::Enabled) => "○ closed",
        _ => status.as_str(),
    }
}

/// Formats a compact Floor Control badge (`● human#2` / `◆ agent#1` / `○ released#1`).
#[must_use]
pub fn format_floor_badge(floor: &RealtimeFloorLease, mode: ColorMode) -> String {
    let label = match (floor.state, mode) {
        (RealtimeFloorState::HumanOwned, ColorMode::Enabled) => "● human",
        (RealtimeFloorState::AgentOwned, ColorMode::Enabled) => "◆ agent",
        (RealtimeFloorState::Released, ColorMode::Enabled) => "○ free",
        (state, _) => state.as_str(),
    };
    format!("{label}#{}", floor.lease_epoch)
}

/// Formats effective [`RealtimeParticipantPermissions`] compactly for human terminal display.
#[must_use]
pub fn format_permissions_compact(perms: &RealtimeParticipantPermissions) -> String {
    let mut out = format!(
        "sub:{} pub:{} data:{}",
        yn(perms.can_subscribe),
        yn(perms.can_publish),
        yn(perms.can_publish_data),
    );
    if !perms.allowed_sources.is_empty() {
        let srcs: Vec<&str> = perms
            .allowed_sources
            .iter()
            .map(|s| s.as_livekit_str())
            .collect();
        let _ = write!(&mut out, " sources=[{}]", srcs.join(","));
    }
    if perms.hidden {
        out.push_str(" hidden");
    }
    if perms.is_agent {
        out.push_str(" agent");
    }
    out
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
        rows.push((
            "Permissions",
            format_permissions_compact(&offer.permissions),
        ));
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
            "\n\n{}\n  • LiveKit Meet: {meet_url}\n  • Network Test: https://livekit.io/connection-test\n  • Inspect Live: om realtime inspect {}\n  • Watch Events: om realtime events --session {}\n  • Close Room:   om realtime session close {}",
            accent("Quick Links", mode),
            resp.session.session_id,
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
    if !resp.session.tracks.is_empty() {
        out.push_str(&render_declared_tracks_block(
            &resp.session.tracks,
            mode,
            max_width,
        ));
    }
    if let Some(ref offer) = resp.join_offer {
        out.push_str("\n\n");
        out.push_str(&render_join_offer(offer, show_token, mode, max_width));
    }
    if !resp.dispatches.is_empty() {
        out.push_str(&render_dispatches_block(&resp.dispatches, mode, max_width));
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
    let mut rows = vec![
        ("Transport", offer.transport.to_string()),
        ("Server URL", offer.url.clone()),
        ("Session ID", offer.session_id.clone()),
        ("Room", offer.room.clone()),
        ("Kind", offer.kind.to_string()),
    ];
    if let Some(ref title) = offer.title {
        rows.push(("Title", title.clone()));
    }
    if let Some(ref rk) = offer.resource_key {
        rows.push(("Resource Key", rk.clone()));
    }
    rows.extend([
        ("Identity", offer.participant_identity.clone()),
        ("Role", offer.role.to_string()),
        (
            "Permissions",
            format_permissions_compact(&offer.permissions),
        ),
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
    ]);
    format!(
        "{}\n{}",
        render_header("Join Offer", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime session leave`.
#[must_use]
pub fn render_session_leave(
    resp: &RealtimeSessionLeaveResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let badge = if resp.left_now {
        success_badge("LEFT", mode)
    } else {
        muted("ALREADY ABSENT", mode)
    };
    let rows = vec![
        ("Session ID", resp.session_id.clone()),
        ("Identity", resp.participant_identity.clone()),
        ("Floor Released", resp.floor_released.to_string()),
        ("Session Closed", resp.session_closed.to_string()),
        ("Floor", format_floor_compact(&resp.floor)),
    ];
    format!(
        "{}  {badge}\n{}",
        render_header("Realtime Session Leave", mode),
        render_kv_table_for_width(&rows, mode, max_width)
    )
}

/// Renders `om realtime session list` with responsive narrow-screen layout and cursor footer.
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
        "Owner / Resource",
        "Floor",
        "Joins",
        "Title",
    ];
    let rows: Vec<Vec<String>> = resp
        .sessions
        .iter()
        .map(|s| {
            let owner_res = match s.resource_key.as_deref() {
                Some(rk) => format!("{} · {rk}", s.owner_source_id),
                None => s.owner_source_id.to_string(),
            };
            vec![
                s.session_id.clone(),
                s.kind.to_string(),
                format_session_status_badge(s.status, mode).to_owned(),
                truncate_single_line(&owner_res, 32),
                format_floor_badge(&s.floor, mode),
                s.joins.len().to_string(),
                s.title
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |t| truncate_single_line(t, 28)),
            ]
        })
        .collect();
    let _ = write!(
        &mut out,
        "\n{}",
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    );
    let total = resp.total.max(resp.sessions.len());
    if resp.has_more
        && let Some(ref cursor) = resp.next_cursor
    {
        let _ = write!(
            &mut out,
            "\n{}",
            muted(
                &format!(
                    "Showing {} of {total} sessions — pass --cursor {cursor} for next page",
                    resp.sessions.len()
                ),
                mode,
            )
        );
    } else if total > 0 {
        let _ = write!(
            &mut out,
            "\n{}",
            muted(
                &format!("Showing {} of {total} sessions", resp.sessions.len()),
                mode
            )
        );
    }
    out
}

/// Renders `om realtime session get`.
#[must_use]
pub fn render_session_get(
    resp: &RealtimeSessionGetResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    render_session_inspect(resp, None, mode, max_width)
}

/// Renders `om realtime inspect` (full session detail + tracks/metadata/revoked joins + live SFU
/// participants + optional active `AgentDispatch` list).
#[must_use]
pub fn render_session_inspect(
    resp: &RealtimeSessionGetResponse,
    dispatches: Option<&[RealtimeDispatchSummary]>,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = format!(
        "{}\n{}",
        render_header("Realtime Session Detail", mode),
        render_session_summary_kv(&resp.session, mode, max_width)
    );

    if !resp.session.tracks.is_empty() {
        out.push_str(&render_declared_tracks_block(
            &resp.session.tracks,
            mode,
            max_width,
        ));
    }
    if !resp.session.joins.is_empty() {
        out.push_str(&render_tracked_joins_block(&resp.session, mode, max_width));
    }
    if !resp.session.revoked_joins.is_empty() {
        out.push_str(&render_revoked_joins_block(&resp.session, mode, max_width));
    }
    if let Some(ref live) = resp.live_participants {
        out.push_str(&render_live_participants_block(live, mode, max_width));
    }
    if let Some(items) = dispatches
        && !items.is_empty()
    {
        out.push_str(&render_dispatches_block(items, mode, max_width));
    }

    out
}

fn render_declared_tracks_block(
    tracks: &[crate::contract::RealtimeTrackSpec],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Role", "Priority", "Codec Hint", "Dynacast"];
    let rows: Vec<Vec<String>> = tracks
        .iter()
        .map(|t| {
            vec![
                t.role.clone(),
                t.priority.to_string(),
                t.codec_hint.clone().unwrap_or_else(|| "-".to_owned()),
                yn(t.dynacast).to_owned(),
            ]
        })
        .collect();
    format!(
        "\n\n{}\n{}",
        accent("Declared Tracks", mode),
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    )
}

fn render_tracked_joins_block(
    session: &RealtimeSessionRecord,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = [
        "Participant Identity",
        "Owner",
        "Role",
        "Permissions",
        "Joined",
    ];
    let rows: Vec<Vec<String>> = session
        .joins
        .values()
        .map(|j| {
            vec![
                j.participant_identity.clone(),
                j.owner_source_id.to_string(),
                j.role.to_string(),
                format_permissions_compact(&j.permissions),
                format_utc_datetime(j.joined_at_ms),
            ]
        })
        .collect();
    format!(
        "\n\n{}\n{}",
        accent("Tracked Joins", mode),
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    )
}

fn render_revoked_joins_block(
    session: &RealtimeSessionRecord,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Revoked Identity", "Reconnect Guard Until"];
    let rows: Vec<Vec<String>> = session
        .revoked_joins
        .iter()
        .map(|(id, guard_ms)| vec![id.clone(), format_utc_datetime(*guard_ms)])
        .collect();
    format!(
        "\n\n{}\n{}",
        accent("Revoked Joins (OSS Fast-Guard)", mode),
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
    )
}

fn render_live_participants_block(
    live: &[crate::contract::RealtimeLiveParticipant],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = format!("\n\n{}", accent("Live SFU Participants", mode));
    if live.is_empty() {
        let _ = write!(
            &mut out,
            "\n{}",
            muted("No participants currently connected on SFU.", mode)
        );
        return out;
    }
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
    out
}

/// Renders `om realtime session update`.
#[must_use]
pub fn render_session_update(
    resp: &RealtimeSessionUpdateResponse,
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let mut out = format!(
        "{}  {}\n{}",
        render_header("Realtime Session Updated", mode),
        success_badge("UPDATED", mode),
        render_session_summary_kv(&resp.session, mode, max_width)
    );
    if !resp.session.tracks.is_empty() {
        out.push_str(&render_declared_tracks_block(
            &resp.session.tracks,
            mode,
            max_width,
        ));
    }
    out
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
                if d.agent_name.is_empty() {
                    "(default)".to_owned()
                } else {
                    d.agent_name.clone()
                },
                d.room.clone(),
                if d.metadata.is_empty() {
                    "-".to_owned()
                } else {
                    truncate_single_line(&d.metadata, 48)
                },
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

/// Renders one live custom signal line for `om realtime events`, `watch`, and `demo --wait`.
#[must_use]
pub fn render_signal_event_line(
    ts_ms: i64,
    name: &str,
    payload: &Value,
    mode: ColorMode,
) -> String {
    let ts = format_utc_datetime(ts_ms);
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("-");
    let rk = payload
        .get("resource_key")
        .and_then(Value::as_str)
        .map(|k| format!(" key={k}"))
        .unwrap_or_default();

    let detail = if name.ends_with(".floor.changed") {
        let state = payload
            .pointer("/floor/state")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let epoch = payload
            .pointer("/floor/lease_epoch")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let holder = payload
            .pointer("/floor/holder_participant_identity")
            .and_then(Value::as_str)
            .map(|h| format!(" holder={h}"))
            .unwrap_or_default();
        format!("floor={state}#{epoch}{holder}")
    } else if name.ends_with(".session.closed") {
        let reason = payload
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        format!("reason={reason}")
    } else if name.ends_with(".participant.evicted") {
        let pid = payload
            .get("participant_identity")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let reason = payload
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        format!("participant={pid} reason={reason}")
    } else if name.ends_with(".session.updated") {
        payload.get("title").and_then(Value::as_str).map_or_else(
            || "metadata/tracks updated".to_owned(),
            |t| format!("title=\"{}\"", truncate_single_line(t, 32)),
        )
    } else {
        let owner = payload
            .get("owner_source_id")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let title = payload
            .get("title")
            .and_then(Value::as_str)
            .map(|t| format!(" title=\"{}\"", truncate_single_line(t, 32)))
            .unwrap_or_default();
        format!("owner={owner}{title}")
    };

    let tag = if name.ends_with(".participant.evicted") {
        error_badge(name, mode)
    } else if name.ends_with(".floor.changed") {
        warning_badge(name, mode)
    } else if name.ends_with(".session.opened") || name.ends_with(".session.updated") {
        success_badge(name, mode)
    } else {
        accent(name, mode)
    };
    format!(
        "{}  {tag}  session={session_id} kind={kind}{rk}  {detail}",
        muted(&ts, mode)
    )
}

/// Renders one snapshot frame for `om realtime watch` (optionally including recent live signals).
#[must_use]
pub fn render_watch_snapshot(
    status: &RealtimeStatusReport,
    sessions: &RealtimeSessionListResponse,
    recent_events: &[String],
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
    let mut out = format!(
        "{}\n{}\n\n{}",
        render_header("Realtime Watch", mode),
        muted(&summary, mode),
        render_session_list(sessions, mode, max_width)
    );
    if !recent_events.is_empty() {
        let _ = write!(&mut out, "\n\n{}", accent("Recent Signals", mode));
        for line in recent_events {
            let _ = write!(&mut out, "\n  {line}");
        }
    }
    out
}

fn render_dispatches_block(
    dispatches: &[RealtimeDispatchSummary],
    mode: ColorMode,
    max_width: Option<u16>,
) -> String {
    let headers = ["Dispatch ID", "Agent Name", "Metadata"];
    let rows: Vec<Vec<String>> = dispatches
        .iter()
        .map(|d| {
            vec![
                d.dispatch_id.clone(),
                if d.agent_name.is_empty() {
                    "(default)".to_owned()
                } else {
                    d.agent_name.clone()
                },
                if d.metadata.is_empty() {
                    "-".to_owned()
                } else {
                    truncate_single_line(&d.metadata, 48)
                },
            ]
        })
        .collect();
    format!(
        "\n\n{}\n{}",
        accent("Agent Dispatches", mode),
        render_table_for_width(&headers, &rows, &[0], mode, max_width)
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
            format!(
                "{} · {}",
                session.kind,
                format_session_status_badge(session.status, mode)
            ),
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
        let idx = usize::from(session.title.is_some()) + 3;
        rows.insert(idx, ("Resource Key", rk.clone()));
    }
    if let Some(ref meta) = session.metadata {
        let rendered = serde_json::to_string(meta).unwrap_or_else(|_| "<invalid>".to_owned());
        rows.push(("Metadata", truncate_single_line(&rendered, 140)));
    }
    if session.status == RealtimeSessionStatus::Closed {
        if let Some(closed_at) = session.closed_at_ms {
            rows.push(("Closed", format_utc_datetime(closed_at)));
        }
        if let Some(reason) = session.close_reason {
            rows.push(("Close Reason", reason.as_str().to_owned()));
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
