// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use om_ext_memory::{
    BankAclGrantInput, BankAclResolver, BankPermission, BotMeta, BotMetaProvider,
    EmbeddingCalibration, HOOK_RECALL_BOT, HOOK_RECALL_SELF, HOOK_RECALL_SHARED,
    MemoryAclSetRequest, MemoryBackend as _, MemoryKind, MemoryOrigin, Result as MemoryResult,
    SqliteBackend, WriteMemoryInput,
};
use proto::store::BotStatus;
use proto::{Actor, BotId, SourceId};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct StubBotMetaProvider {
    bots: HashMap<BotId, BotMeta>,
}

#[async_trait]
impl BotMetaProvider for StubBotMetaProvider {
    async fn fetch_bot_meta(&self, bot_id: &BotId) -> MemoryResult<Option<BotMeta>> {
        Ok(self.bots.get(bot_id).cloned())
    }
}

#[tokio::test]
async fn acl_enforces_foreground_internal_bot_and_default_deny_extension_bot() -> TestResult {
    let dir = tempdir()?;
    let backend = Arc::new(SqliteBackend::open(dir.path().join("acl_unit.db")).await?);

    // Seed a known `work/o-machine` bank so internal Bot auto-matching can discover it.
    backend
        .remember(WriteMemoryInput {
            bank: "work/o-machine".to_owned(),
            kind: MemoryKind::World,
            content: "o-machine uses SQLite WAL".to_owned(),
            tags: Vec::new(),
            entities: Vec::new(),
            origin: MemoryOrigin::Explicit,
            source_actor: "foreground".to_owned(),
            confidence: 1.0,
            valid_from_ms: None,
            ingested_at_ms: 1_700_000_000_000,
            episode_id: None,
            stream_key: None,
            start_event_id: None,
            end_event_id: None,
            embedding: None,
            calibration: EmbeddingCalibration::default(),
        })
        .await?;

    let internal_bot = BotId::new("b_internal")?;
    let social_bot = BotId::new("b_social_alice")?;
    let mut bots = HashMap::new();
    bots.insert(
        internal_bot.clone(),
        BotMeta {
            owner: None,
            name: "o-machine-dev".to_owned(),
            role: "Maintains o-machine memory extension".to_owned(),
            instructions: None,
            labels: BTreeMap::new(),
            status: BotStatus::Idle,
        },
    );
    bots.insert(
        social_bot.clone(),
        BotMeta {
            owner: Some(SourceId::new("ext:social")?),
            name: "alice-receptionist".to_owned(),
            role: "Chats with peer Alice about o-machine #bank:work/o-machine".to_owned(),
            instructions: None,
            labels: BTreeMap::new(),
            status: BotStatus::Idle,
        },
    );

    let resolver = BankAclResolver::new(backend.clone(), Arc::new(StubBotMetaProvider { bots }));
    let known = vec![
        "self/private".to_owned(),
        "self/prefs".to_owned(),
        "work/o-machine".to_owned(),
        "share/public".to_owned(),
        "peer/alice".to_owned(),
    ];

    // 1. Foreground has full read & write across every bank.
    let fg = resolver.resolve_actor(&Actor::Foreground).await?;
    assert!(!fg.default_deny);
    assert!(fg.can_read("self/private"));
    assert!(fg.can_write("self/private"));
    assert!(fg.can_read("peer/alice"));
    assert_eq!(
        fg.hook_read_patterns(HOOK_RECALL_SELF, &Actor::Foreground, &known),
        vec!["self/*"]
    );
    assert_eq!(
        fg.hook_read_patterns(HOOK_RECALL_BOT, &Actor::Foreground, &known),
        Vec::<String>::new()
    );

    // 2. Internal Bot (owner == None): reads self/prefs + bot/<self> + auto-matched work/o-machine,
    //    writes bot/<self> + work/*, NEVER reads/writes self/private.
    let int_actor = Actor::Bot {
        id: internal_bot.clone(),
        name: "o-machine-dev".to_owned(),
        role: Some("Maintains o-machine memory extension".to_owned()),
        hop: 1,
    };
    let int_access = resolver.resolve_actor(&int_actor).await?;
    assert!(!int_access.default_deny);
    assert!(int_access.can_read("self/prefs"));
    assert!(int_access.can_read("bot/b_internal"));
    assert!(int_access.can_read("work/o-machine"));
    assert!(!int_access.can_read("self/private"));
    assert!(!int_access.can_read("share/public"));
    assert!(int_access.can_write("bot/b_internal"));
    assert!(int_access.can_write("work/o-machine"));
    assert!(!int_access.can_write("self/private"));
    assert_eq!(
        int_access.hook_read_patterns(HOOK_RECALL_SELF, &int_actor, &known),
        vec!["self/prefs"]
    );
    assert_eq!(
        int_access.hook_read_patterns(HOOK_RECALL_BOT, &int_actor, &known),
        vec!["bot/b_internal"]
    );
    assert!(
        int_access
            .hook_read_patterns(HOOK_RECALL_SHARED, &int_actor, &known)
            .contains(&"work/o-machine".to_owned())
    );

    // 3. Extension-owned Bot (owner == Some("ext:social")): STRICT Default-Deny!
    //    Even with `#bank:work/o-machine` in its role text, it can ONLY read/write `bot/b_social_alice`.
    let ext_actor = Actor::Bot {
        id: social_bot.clone(),
        name: "alice-receptionist".to_owned(),
        role: Some("Chats with peer Alice about o-machine #bank:work/o-machine".to_owned()),
        hop: 1,
    };
    let ext_access = resolver.resolve_actor(&ext_actor).await?;
    assert!(ext_access.default_deny);
    assert!(ext_access.can_read("bot/b_social_alice"));
    assert!(ext_access.can_write("bot/b_social_alice"));
    assert!(!ext_access.can_read("self/prefs"));
    assert!(!ext_access.can_read("self/private"));
    assert!(!ext_access.can_read("work/o-machine"));
    assert!(!ext_access.can_write("work/o-machine"));
    assert_eq!(
        ext_access.hook_read_patterns(HOOK_RECALL_SELF, &ext_actor, &known),
        Vec::<String>::new()
    );
    assert_eq!(
        ext_access.hook_read_patterns(HOOK_RECALL_SHARED, &ext_actor, &known),
        Vec::<String>::new()
    );

    // 4. Granting explicit read-only `share/public` + read_write `peer/alice` unlocks exact banks.
    backend
        .set_bot_acl(
            &MemoryAclSetRequest {
                bot_id: social_bot.clone(),
                grant: vec![
                    BankAclGrantInput {
                        bank_pattern: "share/public".to_owned(),
                        permission: BankPermission::Read,
                    },
                    BankAclGrantInput {
                        bank_pattern: "peer/alice".to_owned(),
                        permission: BankPermission::ReadWrite,
                    },
                ],
                revoke: Vec::new(),
                replace_all: false,
                source: Some("ext:social".to_owned()),
            },
            "operator",
            1_700_000_010_000,
        )
        .await?;

    let unlocked = resolver.resolve_actor(&ext_actor).await?;
    assert!(unlocked.can_read("share/public"));
    assert!(!unlocked.can_write("share/public"));
    assert!(unlocked.can_read("peer/alice"));
    assert!(unlocked.can_write("peer/alice"));
    assert!(!unlocked.can_read("self/private"));

    Ok(())
}
