// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Semantic-free hierarchical bank ACL resolution (`bot_bank_acl`) with cached `BotRecord.owner`
//! lookup and strict **Default-Deny** enforcement for extension-owned Bots (`owner.is_some()`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use proto::store::BotStatus;
use proto::{Actor, BotId, SourceId};
use sdk::OMachineClient;

use crate::backend::MemoryBackend;
use crate::backend::tokenize::extract_tokens;
use crate::bank::{
    bank_pattern_matches, bot_private_bank, is_self_bank, is_shared_bank, validate_bank_path,
};
use crate::contract::{
    BANK_SELF_PREFS, BANK_WORK_PREFIX, BankAclRule, HOOK_RECALL_BOT, HOOK_RECALL_SELF,
    HOOK_RECALL_SHARED, MemoryError, Result,
};

const MAX_BOT_META_CACHE: usize = 256;

/// Minimal immutable/semi-static metadata about a specialist Bot needed for ACL resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMeta {
    /// Owning extension `SourceId` (`None` for Foreground/operator internal Bots).
    pub owner: Option<SourceId>,
    /// Short human-readable Bot handle (used for `work/*` auto-matching when `owner == None`).
    pub name: String,
    /// One-sentence responsibility summary (checked for `#bank:<path>` hints and `work/*` slugs).
    pub role: String,
    /// Optional detailed domain instructions (checked for `#bank:<path>` hints).
    pub instructions: Option<String>,
    /// Authoritative semantic-free labels used to bind Contact Bots to a verified peer.
    pub labels: BTreeMap<String, String>,
    /// Current persisted Bot lifecycle state.
    pub status: BotStatus,
}

/// Async source fetching [`BotMeta`] on first sighting of a [`BotId`].
#[async_trait]
pub trait BotMetaProvider: Send + Sync {
    /// Looks up live [`BotMeta`] for `bot_id`, returning `Ok(None)` if the Bot does not exist.
    async fn fetch_bot_meta(&self, bot_id: &BotId) -> Result<Option<BotMeta>>;
}

/// Production [`BotMetaProvider`] calling kernel `bot.get` (`SyscallScope::TimelineRead`).
#[derive(Clone)]
pub struct GatewayBotMetaProvider {
    omachine: OMachineClient,
}

impl std::fmt::Debug for GatewayBotMetaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayBotMetaProvider")
            .finish_non_exhaustive()
    }
}

impl GatewayBotMetaProvider {
    /// Wraps an authenticated [`OMachineClient`] for `bot.get` lookups.
    #[must_use]
    pub const fn new(omachine: OMachineClient) -> Self {
        Self { omachine }
    }
}

#[async_trait]
impl BotMetaProvider for GatewayBotMetaProvider {
    async fn fetch_bot_meta(&self, bot_id: &BotId) -> Result<Option<BotMeta>> {
        let record = self
            .omachine
            .bots()
            .get(bot_id)
            .await
            .map_err(|err| MemoryError::Transport(format!("bot.get '{bot_id}': {err}")))?;
        Ok(record.map(|bot| BotMeta {
            owner: bot.owner,
            name: bot.name,
            role: bot.role,
            instructions: bot.instructions,
            labels: bot.labels,
            status: bot.status,
        }))
    }
}

/// Resolved effective read/write bank patterns for a single [`Actor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveBankAccess {
    /// Originating extension owner if this actor is a Bot (`None` for Foreground or internal Bots).
    pub bot_owner: Option<SourceId>,
    /// `true` when strict Default-Deny applies (`bot_owner.is_some()` or unknown Bot metadata).
    pub default_deny: bool,
    /// Explicit persisted `bot_bank_acl` rows (empty for `Actor::Foreground`).
    pub explicit_rules: Vec<BankAclRule>,
    /// Union of default + explicit read patterns.
    pub read_patterns: Vec<String>,
    /// Union of default + explicit write patterns.
    pub write_patterns: Vec<String>,
}

impl EffectiveBankAccess {
    /// Returns `true` when this actor may read memories in `bank`.
    #[must_use]
    pub fn can_read(&self, bank: &str) -> bool {
        self.read_patterns
            .iter()
            .any(|pat| bank_pattern_matches(pat, bank))
    }

    /// Returns `true` when this actor may write memories into `bank`.
    #[must_use]
    pub fn can_write(&self, bank: &str) -> bool {
        self.write_patterns
            .iter()
            .any(|pat| bank_pattern_matches(pat, bank))
    }

    /// Intersects this actor's read patterns with the semantic scope of a named `BeforeInfer` hook
    /// (`recall_self`, `recall_shared`, `recall_bot`), returning allowed patterns for that hook.
    #[must_use]
    pub fn hook_read_patterns(
        &self,
        hook_id: &str,
        actor: &Actor,
        known_banks: &[String],
    ) -> Vec<String> {
        match hook_id {
            HOOK_RECALL_SELF => {
                // Collect `self/*` patterns explicitly or wildcard-permitted.
                if self.read_patterns.iter().any(|p| p == "*" || p == "self/*") {
                    return vec!["self/*".to_owned()];
                }
                self.read_patterns
                    .iter()
                    .filter(|p| is_self_bank(p))
                    .cloned()
                    .collect()
            }
            HOOK_RECALL_BOT => match actor {
                Actor::Bot { id, .. } => {
                    let own = bot_private_bank(id);
                    if self.can_read(&own) {
                        vec![own]
                    } else {
                        Vec::new()
                    }
                }
                Actor::Foreground | Actor::Control { .. } | Actor::Extension { .. } => Vec::new(),
            },
            HOOK_RECALL_SHARED => {
                // Evaluate against concrete known shared banks plus any explicit shared patterns so
                // neither `self/*` nor `bot/*` can ever leak through `recall_shared`.
                let mut allowed = BTreeSet::new();
                for pat in &self.read_patterns {
                    if pat != "*" && is_shared_bank(pat) {
                        allowed.insert(pat.clone());
                    }
                }
                for bank in known_banks {
                    if is_shared_bank(bank) && self.can_read(bank) {
                        allowed.insert(bank.clone());
                    }
                }
                allowed.into_iter().collect()
            }
            _ => Vec::new(),
        }
    }
}

/// Resolves semantic-free hierarchical bank access for `Foreground`, internal Bots (`owner == None`),
/// and extension-owned Bots (`owner.is_some()`, strict Default-Deny).
pub struct BankAclResolver {
    backend: Arc<dyn MemoryBackend>,
    meta_provider: Arc<dyn BotMetaProvider>,
    meta_cache: RwLock<HashMap<BotId, BotMeta>>,
}

impl std::fmt::Debug for BankAclResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BankAclResolver").finish_non_exhaustive()
    }
}

impl BankAclResolver {
    /// Creates a [`BankAclResolver`] backed by `backend` and `meta_provider`.
    #[must_use]
    pub fn new(backend: Arc<dyn MemoryBackend>, meta_provider: Arc<dyn BotMetaProvider>) -> Self {
        Self {
            backend,
            meta_provider,
            meta_cache: RwLock::new(HashMap::new()),
        }
    }

    /// Invalidates cached metadata for `bot_id` (invoked on `Signal::BotStatusChanged`).
    pub fn invalidate_bot(&self, bot_id: &BotId) {
        self.meta_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(bot_id);
    }

    /// Resolves effective read/write bank access for `actor`.
    pub async fn resolve_actor(&self, actor: &Actor) -> Result<EffectiveBankAccess> {
        match actor {
            Actor::Foreground | Actor::Control { .. } => Ok(EffectiveBankAccess {
                bot_owner: None,
                default_deny: false,
                explicit_rules: Vec::new(),
                read_patterns: vec!["*".to_owned()],
                write_patterns: vec!["*".to_owned()],
            }),
            Actor::Bot { id, .. } => self.resolve_bot(id).await,
            Actor::Extension { .. } => Ok(EffectiveBankAccess {
                bot_owner: None,
                default_deny: true,
                explicit_rules: Vec::new(),
                read_patterns: Vec::new(),
                write_patterns: Vec::new(),
            }),
        }
    }

    /// Fetches current persisted Bot metadata without consulting the ACL cache.
    pub async fn fetch_bot_meta(&self, bot_id: &BotId) -> Result<Option<BotMeta>> {
        self.meta_provider.fetch_bot_meta(bot_id).await
    }

    /// Resolves effective read/write bank access for specialist `bot_id`.
    pub async fn resolve_bot(&self, bot_id: &BotId) -> Result<EffectiveBankAccess> {
        let meta = self.get_or_fetch_bot_meta(bot_id).await?;
        self.resolve_bot_with_meta(bot_id, meta.as_ref()).await
    }

    /// Resolves effective read/write bank access for specialist `bot_id` using pre-fetched
    /// [`BotMeta`] without issuing a duplicate `bot.get` RPC or retaining terminal Bot entries
    /// in `meta_cache`.
    pub async fn resolve_bot_with_meta(
        &self,
        bot_id: &BotId,
        meta: Option<&BotMeta>,
    ) -> Result<EffectiveBankAccess> {
        let explicit_rules = self.backend.get_bot_acl(bot_id).await?;

        let own_bank = bot_private_bank(bot_id);
        let mut read_set = BTreeSet::new();
        let mut write_set = BTreeSet::new();

        // Every Bot always owns its private `bot/<self>` bank.
        read_set.insert(own_bank.clone());
        write_set.insert(own_bank);

        // Fail-safe Default-Deny whenever `owner.is_some()` OR bot metadata cannot be confirmed.
        let (bot_owner, default_deny) = match meta {
            Some(info) if info.owner.is_none() => {
                // Foreground/operator-owned internal Bot:
                // - Reads `self/prefs` + auto-matched `work/*` (NEVER `self/private` by default).
                // - Writes `work/*` alongside `bot/<self>`.
                read_set.insert(BANK_SELF_PREFS.to_owned());
                write_set.insert(format!("{BANK_WORK_PREFIX}*"));

                let known_banks: Vec<String> = self
                    .backend
                    .list_banks()
                    .await?
                    .into_iter()
                    .map(|b| b.bank)
                    .collect();
                for matched_bank in auto_match_work_banks(info, &known_banks) {
                    read_set.insert(matched_bank);
                }
                (None, false)
            }
            Some(info) => {
                // Extension-owned Bot (`owner.is_some()`): strict Default-Deny outside `bot/<self>`.
                (info.owner.clone(), true)
            }
            None => (None, true),
        };

        // Union with explicit persisted `bot_bank_acl` rules.
        for rule in &explicit_rules {
            if rule.permission.allows_read() {
                read_set.insert(rule.bank_pattern.clone());
            }
            if rule.permission.allows_write() {
                write_set.insert(rule.bank_pattern.clone());
            }
        }

        Ok(EffectiveBankAccess {
            bot_owner,
            default_deny,
            explicit_rules,
            read_patterns: read_set.into_iter().collect(),
            write_patterns: write_set.into_iter().collect(),
        })
    }

    /// Asserts that `actor` has read access on `bank`, returning `MemoryError::Unauthorized` if denied.
    pub async fn require_read(&self, actor: &Actor, bank: &str) -> Result<EffectiveBankAccess> {
        let access = self.resolve_actor(actor).await?;
        if !access.can_read(bank) {
            return Err(MemoryError::Unauthorized(format!(
                "actor '{actor}' is not permitted to read memory bank '{bank}'"
            )));
        }
        Ok(access)
    }

    /// Asserts that `actor` has write access on `bank`, returning `MemoryError::Unauthorized` if denied.
    pub async fn require_write(&self, actor: &Actor, bank: &str) -> Result<EffectiveBankAccess> {
        validate_bank_path(bank)?;
        let access = self.resolve_actor(actor).await?;
        if !access.can_write(bank) {
            return Err(MemoryError::Unauthorized(format!(
                "actor '{actor}' is not permitted to write memory bank '{bank}'"
            )));
        }
        Ok(access)
    }

    async fn get_or_fetch_bot_meta(&self, bot_id: &BotId) -> Result<Option<BotMeta>> {
        if let Some(cached) = self
            .meta_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(bot_id)
            .cloned()
        {
            return Ok(Some(cached));
        }
        let fetched = self.meta_provider.fetch_bot_meta(bot_id).await?;
        if let Some(ref meta) = fetched {
            let mut cache = self
                .meta_cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cache.len() >= MAX_BOT_META_CACHE
                && !cache.contains_key(bot_id)
                && let Some(evict_key) = cache.keys().next().cloned()
            {
                cache.remove(&evict_key);
            }
            cache.insert(bot_id.clone(), meta.clone());
        }
        Ok(fetched)
    }
}

/// Auto-matches `work/*` banks for internal Bots (`owner == None`) using:
/// 1. Explicit `#bank:<path>` hints inside `role` or `instructions` (strictly limited to `work/*`
///    so hints can never escalate into `self/private` or `share/*`).
/// 2. Token overlap between `Bot { name, role }` and the slug segment of known `work/<slug>` banks.
fn auto_match_work_banks(meta: &BotMeta, known_banks: &[String]) -> Vec<String> {
    let mut matched = BTreeSet::new();

    let combined = match meta.instructions.as_deref() {
        Some(instr) => format!("{} {} {}", meta.name, meta.role, instr),
        None => format!("{} {}", meta.name, meta.role),
    };

    // 1. Explicit `#bank:work/<slug>` hints.
    for word in combined.split_whitespace() {
        if let Some(raw_bank) = word.strip_prefix("#bank:") {
            let trimmed = raw_bank.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ')' | ']'));
            if trimmed.starts_with(BANK_WORK_PREFIX) && validate_bank_path(trimmed).is_ok() {
                matched.insert(trimmed.to_owned());
            }
        }
    }

    // 2. Slug match against known `work/*` banks.
    let bot_tokens: BTreeSet<String> = extract_tokens(&format!("{} {}", meta.name, meta.role))
        .into_iter()
        .collect();
    if !bot_tokens.is_empty() {
        for bank in known_banks {
            let Some(slug) = bank.strip_prefix(BANK_WORK_PREFIX) else {
                continue;
            };
            let slug_tokens: Vec<String> = extract_tokens(slug);
            if !slug_tokens.is_empty()
                && slug_tokens
                    .iter()
                    .all(|tok| bot_tokens.contains(tok.as_str()))
            {
                matched.insert(bank.clone());
            }
        }
    }

    matched.into_iter().collect()
}
