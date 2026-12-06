// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Zero-dependency, bounded-memory per-IP and global token-bucket rate limiter protecting
//! public-internet unauthenticated endpoints (`/v1/identity`, `/v1/pair/redeem`) and shedding
//! repeated `401 Unauthorized` bursts before bearer digest scanning.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::Instant;

/// Default `GET /v1/identity` requests per minute per client IP/subnet (`30/min`).
pub const DEFAULT_IDENTITY_PER_MIN: u32 = 30;
/// Default `POST /v1/pair/redeem` requests per minute per client IP/subnet (`10/min`).
pub const DEFAULT_PAIR_REDEEM_PER_MIN: u32 = 10;
/// Default `401 Unauthorized` failures per minute per client IP/subnet before shedding (`20/min`).
pub const DEFAULT_AUTH_FAILURES_PER_MIN: u32 = 20;
/// Default global multiplier applied on top of per-IP buckets (`10x`; `0` disables global caps).
pub const DEFAULT_GLOBAL_MULTIPLIER: u32 = 10;

const MAX_TRACKED_IPS: usize = 4096;
/// Exact fixed-point scale matching `60_000 ms/min` so `1 ms` refills exactly `rate_per_min`
/// scaled units with zero division and zero truncation drift.
const TOKEN_SCALE: u64 = 60_000;
const UNITS_PER_SEC_SCALE: u64 = 1_000;

/// Rate-limiting thresholds configured on [`crate::ServerConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitConfig {
    /// Master switch (`true` by default; `false` bypasses all buckets).
    pub enabled: bool,
    /// Per-IP (`/32` IPv4 or `/64` IPv6) requests per minute for `GET /v1/identity` (`0` disables).
    pub identity_per_min: u32,
    /// Per-IP (`/32` IPv4 or `/64` IPv6) requests per minute for `POST /v1/pair/redeem` (`0` disables).
    pub pair_redeem_per_min: u32,
    /// Per-IP (`/32` IPv4 or `/64` IPv6) `401 Unauthorized` failures per minute before shedding (`0` disables).
    pub auth_failures_per_min: u32,
    /// Global aggregate bucket multiplier for unauthenticated public endpoints (`10` default; `0` disables global caps).
    pub global_multiplier: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            identity_per_min: DEFAULT_IDENTITY_PER_MIN,
            pair_redeem_per_min: DEFAULT_PAIR_REDEEM_PER_MIN,
            auth_failures_per_min: DEFAULT_AUTH_FAILURES_PER_MIN,
            global_multiplier: DEFAULT_GLOBAL_MULTIPLIER,
        }
    }
}

impl RateLimitConfig {
    /// Returns a [`RateLimitConfig`] with all rate limiting disabled.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            identity_per_min: 0,
            pair_redeem_per_min: 0,
            auth_failures_per_min: 0,
            global_multiplier: 0,
        }
    }
}

/// Public gateway endpoint category tracked by [`RateLimiter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitBucket {
    /// `GET /v1/identity` (guards Ed25519 live nonce signing CPU).
    Identity,
    /// `POST /v1/pair/redeem` (guards pairing redemption flood/scanning).
    PairRedeem,
}

#[derive(Debug, Clone, Copy)]
struct BucketSpec {
    rate_per_min: u32,
    burst: u32,
}

impl BucketSpec {
    const fn from_per_min(rate_per_min: u32) -> Self {
        Self {
            rate_per_min,
            burst: rate_per_min,
        }
    }

    const fn capacity_scaled(self) -> u64 {
        (self.burst as u64).saturating_mul(TOKEN_SCALE)
    }

    /// Computes exact added scaled tokens over `elapsed_ms` (`elapsed_ms * rate_per_min`, zero drift).
    fn refill_scaled(self, elapsed_ms: u64) -> u64 {
        if self.rate_per_min == 0 || elapsed_ms == 0 {
            return 0;
        }
        elapsed_ms.saturating_mul(u64::from(self.rate_per_min))
    }

    /// Computes whole seconds (`>= 1`) required to accumulate `deficit_scaled` units.
    fn retry_after_secs(self, deficit_scaled: u64) -> u64 {
        if self.rate_per_min == 0 || deficit_scaled == 0 {
            return 1;
        }
        let per_sec = u128::from(self.rate_per_min).saturating_mul(u128::from(UNITS_PER_SEC_SCALE));
        let secs = u128::from(deficit_scaled).div_ceil(per_sec);
        u64::try_from(secs).unwrap_or(60).max(1)
    }
}

#[derive(Debug, Clone, Copy)]
struct TokenBucket {
    tokens_scaled: u64,
    last_refill_ms: u64,
}

impl TokenBucket {
    const fn new_full(spec: BucketSpec, now_ms: u64) -> Self {
        Self {
            tokens_scaled: spec.capacity_scaled(),
            last_refill_ms: now_ms,
        }
    }

    fn effective_tokens_at(&self, spec: BucketSpec, now_ms: u64) -> u64 {
        let elapsed = now_ms.saturating_sub(self.last_refill_ms);
        self.tokens_scaled
            .saturating_add(spec.refill_scaled(elapsed))
            .min(spec.capacity_scaled())
    }

    fn refill(&mut self, spec: BucketSpec, now_ms: u64) {
        let elapsed = now_ms.saturating_sub(self.last_refill_ms);
        if elapsed == 0 {
            return;
        }
        self.tokens_scaled = self.effective_tokens_at(spec, now_ms);
        self.last_refill_ms = now_ms;
    }

    fn check_available(&mut self, spec: BucketSpec, now_ms: u64) -> std::result::Result<(), u64> {
        self.refill(spec, now_ms);
        if self.tokens_scaled >= TOKEN_SCALE {
            Ok(())
        } else {
            Err(spec.retry_after_secs(TOKEN_SCALE.saturating_sub(self.tokens_scaled)))
        }
    }

    fn try_consume(&mut self, spec: BucketSpec, now_ms: u64) -> std::result::Result<(), u64> {
        self.refill(spec, now_ms);
        if self.tokens_scaled >= TOKEN_SCALE {
            self.tokens_scaled -= TOKEN_SCALE;
            Ok(())
        } else {
            Err(spec.retry_after_secs(TOKEN_SCALE.saturating_sub(self.tokens_scaled)))
        }
    }

    fn consume_saturating(&mut self, spec: BucketSpec, now_ms: u64) {
        self.refill(spec, now_ms);
        self.tokens_scaled = self.tokens_scaled.saturating_sub(TOKEN_SCALE);
    }

    fn is_full_at(&self, spec: BucketSpec, now_ms: u64) -> bool {
        self.effective_tokens_at(spec, now_ms) >= spec.capacity_scaled()
    }
}

struct IpTable {
    per_ip_spec: BucketSpec,
    global_spec: Option<BucketSpec>,
    global: Option<TokenBucket>,
    entries: HashMap<IpAddr, TokenBucket>,
}

impl IpTable {
    fn new(per_ip_spec: BucketSpec, global_multiplier: Option<u32>) -> Self {
        let global_spec = global_multiplier.and_then(|mult| {
            if mult == 0 {
                return None;
            }
            let rate = per_ip_spec.rate_per_min.saturating_mul(mult);
            let burst = per_ip_spec.burst.saturating_mul(mult);
            (rate > 0).then_some(BucketSpec {
                rate_per_min: rate,
                burst: burst.max(1),
            })
        });
        let global = global_spec.map(|spec| TokenBucket::new_full(spec, 0));
        Self {
            per_ip_spec,
            global_spec,
            global,
            entries: HashMap::new(),
        }
    }

    fn ensure_capacity(&mut self, ip: IpAddr, now_ms: u64) {
        if self.entries.contains_key(&ip) || self.entries.len() < MAX_TRACKED_IPS {
            return;
        }
        let spec = self.per_ip_spec;
        self.entries.retain(|_, b| !b.is_full_at(spec, now_ms));
        if self.entries.len() >= MAX_TRACKED_IPS {
            // Evict the least-penalized (highest current token level) entry first, breaking ties
            // by oldest `last_refill_ms`, so actively penalized 0-token attackers are never evicted
            // by fresh spoofed IPs.
            if let Some(evict_ip) = self
                .entries
                .iter()
                .max_by_key(|(_, b)| {
                    (
                        b.effective_tokens_at(spec, now_ms),
                        std::cmp::Reverse(b.last_refill_ms),
                    )
                })
                .map(|(k, _)| *k)
            {
                self.entries.remove(&evict_ip);
            }
        }
    }

    fn check_and_consume(&mut self, ip: IpAddr, now_ms: u64) -> std::result::Result<(), u64> {
        if self.per_ip_spec.rate_per_min == 0 {
            return Ok(());
        }
        if let (Some(spec), Some(global)) = (self.global_spec, self.global.as_mut()) {
            global.check_available(spec, now_ms)?;
        }
        self.ensure_capacity(ip, now_ms);
        let spec = self.per_ip_spec;
        let bucket = self
            .entries
            .entry(ip)
            .or_insert_with(|| TokenBucket::new_full(spec, now_ms));
        bucket.try_consume(spec, now_ms)?;
        if let (Some(spec), Some(global)) = (self.global_spec, self.global.as_mut()) {
            global.consume_saturating(spec, now_ms);
        }
        Ok(())
    }

    fn check_available_only(&mut self, ip: IpAddr, now_ms: u64) -> std::result::Result<(), u64> {
        if self.per_ip_spec.rate_per_min == 0 {
            return Ok(());
        }
        let Some(bucket) = self.entries.get_mut(&ip) else {
            return Ok(());
        };
        bucket.check_available(self.per_ip_spec, now_ms)
    }

    fn record_penalty(&mut self, ip: IpAddr, now_ms: u64) {
        if self.per_ip_spec.rate_per_min == 0 {
            return;
        }
        self.ensure_capacity(ip, now_ms);
        let spec = self.per_ip_spec;
        let bucket = self
            .entries
            .entry(ip)
            .or_insert_with(|| TokenBucket::new_full(spec, now_ms));
        bucket.consume_saturating(spec, now_ms);
    }
}

/// Canonicalizes an IP address into its rate-limiting key: exact `/32` for IPv4 (and IPv4-mapped
/// IPv6) and `/64` subnet prefix for IPv6 per RFC 6177 to prevent trivial `/64` address rotation.
#[inline]
fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (!0_u128 << 64))),
    }
}

/// Bounded-memory concurrent rate limiter mounted on [`crate::GatewayServer`].
pub struct RateLimiter {
    enabled: bool,
    origin: Instant,
    identity: Mutex<IpTable>,
    pair_redeem: Mutex<IpTable>,
    auth_failure: Mutex<IpTable>,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl RateLimiter {
    /// Creates a new [`RateLimiter`] enforcing `config`.
    #[must_use]
    pub fn new(config: &RateLimitConfig) -> Self {
        let identity_spec = BucketSpec::from_per_min(config.identity_per_min);
        let pair_spec = BucketSpec::from_per_min(config.pair_redeem_per_min);
        let auth_spec = BucketSpec::from_per_min(config.auth_failures_per_min);
        let identity_mult = (config.global_multiplier > 0).then_some(config.global_multiplier);
        let pair_mult = (config.global_multiplier > 0).then_some(
            config
                .global_multiplier
                .saturating_mul(6)
                .div_ceil(10)
                .max(1),
        );
        Self {
            enabled: config.enabled,
            origin: Instant::now(),
            identity: Mutex::new(IpTable::new(identity_spec, identity_mult)),
            pair_redeem: Mutex::new(IpTable::new(pair_spec, pair_mult)),
            // Deliberately per-IP / IPv6-/64 without a global cap: a global failure bucket would
            // let a botnet spraying invalid tokens lock out legitimate operators' valid tokens.
            auth_failure: Mutex::new(IpTable::new(auth_spec, None)),
        }
    }

    /// Consumes one token from `bucket` for `ip`, returning `Err(retry_after_secs)` when limited.
    pub fn check_and_consume(
        &self,
        bucket: RateLimitBucket,
        ip: IpAddr,
    ) -> std::result::Result<(), u64> {
        self.check_and_consume_at(bucket, ip, self.elapsed_ms())
    }

    /// Checks whether `ip` is currently allowed to attempt authentication without consuming budget.
    pub fn check_auth_allowed(&self, ip: IpAddr) -> std::result::Result<(), u64> {
        self.check_auth_allowed_at(ip, self.elapsed_ms())
    }

    /// Records a `401 Unauthorized` failure against `ip`.
    pub fn record_auth_failure(&self, ip: IpAddr) {
        self.record_auth_failure_at(ip, self.elapsed_ms());
    }

    /// Deterministic clock-injected variant of [`Self::check_and_consume`] for unit verification.
    pub fn check_and_consume_at(
        &self,
        bucket: RateLimitBucket,
        ip: IpAddr,
        now_ms: u64,
    ) -> std::result::Result<(), u64> {
        if !self.enabled {
            return Ok(());
        }
        let key = rate_limit_key(ip);
        let table = match bucket {
            RateLimitBucket::Identity => &self.identity,
            RateLimitBucket::PairRedeem => &self.pair_redeem,
        };
        table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .check_and_consume(key, now_ms)
    }

    /// Deterministic clock-injected variant of [`Self::check_auth_allowed`].
    pub fn check_auth_allowed_at(&self, ip: IpAddr, now_ms: u64) -> std::result::Result<(), u64> {
        if !self.enabled {
            return Ok(());
        }
        let key = rate_limit_key(ip);
        self.auth_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .check_available_only(key, now_ms)
    }

    /// Deterministic clock-injected variant of [`Self::record_auth_failure`].
    pub fn record_auth_failure_at(&self, ip: IpAddr, now_ms: u64) {
        if !self.enabled {
            return;
        }
        let key = rate_limit_key(ip);
        self.auth_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_penalty(key, now_ms);
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}
