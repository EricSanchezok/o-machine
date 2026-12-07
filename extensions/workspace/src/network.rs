// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Startup network reachability probe and zero-config package-registry mirror selection.
//!
//! Runs once at `oms-ext-workspace` daemon startup (never inside library unit tests or per `exec`)
//! to detect whether global package registries (`pypi.org`, `registry.npmjs.org`) are blocked or
//! severely degraded relative to Mainland China mirrors (`mirrors.aliyun.com`,
//! `registry.npmmirror.com`), injecting non-secret mirror defaults only for keys not already set
//! by the operator.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt as _};

use crate::contract::{MirrorMode, MirrorProfile};

/// If a global upstream probe completes within this latency (`400 ms`), short-circuit immediately
/// to [`MirrorProfile::Global`] without waiting for slower cross-region mirror probes.
pub const GLOBAL_FAST_THRESHOLD_MS: u64 = 400;

/// Global latency above which a `> 3x` faster Mainland China mirror triggers [`MirrorProfile::Cn`].
pub const GLOBAL_DEGRADED_THRESHOLD_MS: u64 = 600;

/// Hard upper bound (`1_500 ms`) for the entire startup mirror probe so offline or air-gapped
/// containers never stall daemon startup.
pub const MIRROR_PROBE_TIMEOUT_MS: u64 = 1_500;

const GLOBAL_PROBE_URLS: &[&str] = &["https://pypi.org/simple/", "https://registry.npmjs.org/"];

const CHINA_PROBE_URLS: &[&str] = &[
    "https://mirrors.aliyun.com/pypi/simple/",
    "https://registry.npmmirror.com/",
];

/// Non-secret Mainland China package-registry mirror defaults injected when [`MirrorProfile::Cn`]
/// is active and the operator has not explicitly set the corresponding variable.
pub const CHINA_MIRROR_ENV_DEFAULTS: &[(&str, &str)] = &[
    (
        "UV_DEFAULT_INDEX",
        "https://mirrors.aliyun.com/pypi/simple/",
    ),
    (
        "UV_PYTHON_INSTALL_MIRROR",
        "https://registry.npmmirror.com/-/binary/python-build-standalone/",
    ),
    ("PIP_INDEX_URL", "https://mirrors.aliyun.com/pypi/simple/"),
    ("NPM_CONFIG_REGISTRY", "https://registry.npmmirror.com"),
    ("GOPROXY", "https://goproxy.cn,direct"),
    ("RUSTUP_DIST_SERVER", "https://rsproxy.cn"),
    ("RUSTUP_UPDATE_ROOT", "https://rsproxy.cn/rustup"),
    ("HF_ENDPOINT", "https://hf-mirror.com"),
];

/// Pure deterministic selector choosing [`MirrorProfile`] from observed global vs China probe RTTs.
#[must_use]
pub fn select_mirror_profile(
    global_rtt: Option<Duration>,
    cn_rtt: Option<Duration>,
) -> MirrorProfile {
    match (global_rtt, cn_rtt) {
        (None, Some(_)) => MirrorProfile::Cn,
        (Some(global), Some(cn))
            if global > Duration::from_millis(GLOBAL_DEGRADED_THRESHOLD_MS)
                && cn.saturating_mul(3) < global =>
        {
            MirrorProfile::Cn
        }
        _ => MirrorProfile::Global,
    }
}

/// Applies resolved [`MirrorProfile`] defaults onto `child_env` without overwriting any explicitly
/// configured operator environment variable.
pub fn apply_mirror_defaults(child_env: &mut BTreeMap<String, String>, profile: MirrorProfile) {
    if profile != MirrorProfile::Cn {
        return;
    }
    let has_explicit_uv_index = child_env.contains_key("UV_INDEX_URL");
    for (key, value) in CHINA_MIRROR_ENV_DEFAULTS {
        if *key == "UV_DEFAULT_INDEX" && has_explicit_uv_index {
            continue;
        }
        child_env
            .entry((*key).to_owned())
            .or_insert_with(|| (*value).to_owned());
    }
}

/// Resolves the active [`MirrorProfile`] for `mode` using a bounded concurrent HTTPS `HEAD` race
/// when `mode == MirrorMode::Auto` (honoring any ambient `HTTP_PROXY` / `HTTPS_PROXY` settings).
pub async fn resolve_mirror_profile(mode: MirrorMode) -> MirrorProfile {
    match mode {
        MirrorMode::Global => return MirrorProfile::Global,
        MirrorMode::Cn => return MirrorProfile::Cn,
        MirrorMode::Auto => {}
    }

    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(1_200))
        .timeout(Duration::from_millis(MIRROR_PROBE_TIMEOUT_MS))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("oms-ext-workspace/", env!("CARGO_PKG_VERSION")))
        .build()
    else {
        return MirrorProfile::Global;
    };

    let global_fut = probe_fastest_reachable(&client, GLOBAL_PROBE_URLS);
    let cn_fut = probe_fastest_reachable(&client, CHINA_PROBE_URLS);
    tokio::pin!(global_fut);
    tokio::pin!(cn_fut);

    let mut global_rtt: Option<Option<Duration>> = None;
    let mut cn_rtt: Option<Option<Duration>> = None;

    loop {
        tokio::select! {
            res = &mut global_fut, if global_rtt.is_none() => {
                if let Some(rtt) = res
                    && rtt <= Duration::from_millis(GLOBAL_FAST_THRESHOLD_MS)
                {
                    return MirrorProfile::Global;
                }
                global_rtt = Some(res);
            }
            res = &mut cn_fut, if cn_rtt.is_none() => {
                cn_rtt = Some(res);
            }
        }
        if let (Some(g), Some(c)) = (global_rtt, cn_rtt) {
            return select_mirror_profile(g, c);
        }
    }
}

async fn probe_fastest_reachable(client: &reqwest::Client, urls: &[&str]) -> Option<Duration> {
    let mut pending: FuturesUnordered<_> = urls
        .iter()
        .map(|&url| probe_single_url(client, url))
        .collect();
    while let Some(res) = pending.next().await {
        if let Some(rtt) = res {
            return Some(rtt);
        }
    }
    None
}

async fn probe_single_url(client: &reqwest::Client, url: &str) -> Option<Duration> {
    let started = Instant::now();
    let resp = client.head(url).send().await.ok()?;
    let status = resp.status();
    (status.is_success() || status.is_redirection()).then(|| started.elapsed())
}
