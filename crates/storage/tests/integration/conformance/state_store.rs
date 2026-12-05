// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`StateStore`].

use std::sync::Arc;

use kernel::store::StateStore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::task::JoinSet;

use crate::TestResult;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TypedCursor {
    through_id: u64,
    summary: String,
}

pub(crate) async fn run(store: Arc<dyn StateStore>) -> TestResult {
    verify_crud_typed_and_prefix_scan(&store).await?;
    verify_concurrent_cas_linearizability(&store).await?;
    Ok(())
}

async fn verify_crud_typed_and_prefix_scan(store: &Arc<dyn StateStore>) -> TestResult {
    assert!(store.get("missing").await?.is_none());
    store.delete("missing").await?;

    store.set("app:b", json!(2)).await?;
    store.set("app:a", json!(1)).await?;
    store.set("app:c", json!(3)).await?;
    store.set("other:a", json!(99)).await?;

    assert_eq!(store.get("app:a").await?, Some(json!(1)));
    assert!(
        store.scan("app:", 0).await?.is_empty(),
        "expected empty scan for limit 0"
    );

    let scanned = store.scan("app:", 2).await?;
    assert_eq!(
        scanned,
        vec![
            ("app:a".to_owned(), json!(1)),
            ("app:b".to_owned(), json!(2))
        ]
    );

    store.delete("app:b").await?;
    assert!(store.get("app:b").await?.is_none());

    // Typed trait-object helpers (`set_typed`, `get_typed`, `compare_and_set_typed`).
    let dyn_store: &dyn StateStore = store.as_ref();
    let v1 = TypedCursor {
        through_id: 10,
        summary: "v1".to_owned(),
    };
    let v2 = TypedCursor {
        through_id: 20,
        summary: "v2".to_owned(),
    };
    assert!(
        dyn_store
            .compare_and_set_typed("typed:cur", None, &v1)
            .await?
    );
    assert!(
        !dyn_store
            .compare_and_set_typed("typed:cur", None, &v2)
            .await?
    );
    assert!(
        dyn_store
            .compare_and_set_typed("typed:cur", Some(&v1), &v2)
            .await?
    );
    assert_eq!(
        dyn_store.get_typed::<TypedCursor>("typed:cur").await?,
        Some(v2)
    );
    Ok(())
}

async fn verify_concurrent_cas_linearizability(store: &Arc<dyn StateStore>) -> TestResult {
    store.set("cas:slot", json!({ "gen": 0 })).await?;

    let mut set = JoinSet::new();
    for worker in 0..16_u32 {
        let store = Arc::clone(store);
        set.spawn(async move {
            let expected = json!({ "gen": 0 });
            store
                .compare_and_set("cas:slot", Some(&expected), json!({ "winner": worker }))
                .await
        });
    }

    let mut winners = 0_usize;
    while let Some(joined) = set.join_next().await {
        if joined?? {
            winners += 1;
        }
    }
    assert_eq!(winners, 1);
    Ok(())
}
