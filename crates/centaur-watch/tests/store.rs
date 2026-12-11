use centaur_watch::{
    ClaimWatchInput, InboundSignal, PatchWatchInput, SignalKind, WatchDispatch, WatchError,
    WatchStatus, WatchStore, run_migrations,
};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn signal(store: &WatchStore, value: Value) -> u64 {
    let signal: InboundSignal = serde_json::from_value(value).unwrap();
    store.apply_signal(&signal).await.unwrap().matched_watches
}

async fn dispatch(store: &WatchStore) -> WatchDispatch {
    assert_eq!(store.prepare_due_dispatches(10).await.unwrap(), 1);
    let mut dispatches = store.claim_pending_dispatches(10, 60).await.unwrap();
    assert_eq!(dispatches.len(), 1);
    dispatches.pop().unwrap()
}

async fn complete(store: &WatchStore, dispatch: &WatchDispatch) {
    store
        .mark_submitted(
            &dispatch.id,
            dispatch.lease_token.as_deref().unwrap(),
            "test",
        )
        .await
        .unwrap();
    sqlx::query("UPDATE watch.watch_dispatches SET next_try_at = now() WHERE id = $1")
        .bind(&dispatch.id)
        .execute(store.pool())
        .await
        .unwrap();
    let submitted = store
        .claim_pending_dispatches(10, 60)
        .await
        .unwrap()
        .pop()
        .unwrap();
    store
        .mark_completed(&submitted.id, submitted.lease_token.as_deref().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn watch_store_preserves_pending_work_and_only_commits_successful_watermarks() {
    let Ok(url) = std::env::var("WATCH_TEST_DATABASE_URL") else {
        eprintln!(
            "skipping Postgres integration test; set WATCH_TEST_DATABASE_URL to a disposable database"
        );
        return;
    };
    let pool = PgPool::connect(&url).await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0001_watch_schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO watch.session_watches (principal, resource_key, role, thread_key, fallback_at, expires_at)
         VALUES ('legacy', 'slack:thread:c123:123.456', 'default', 'slack:C123:123.456', now() + interval '1 hour', now() + interval '1 hour'),
                ('legacy', 'slack:thread:C123:123.456000', 'default', 'slack:C123:123.456', now() + interval '1 hour', now() + interval '1 hour'),
                ('legacy', 'slack:thread:g123:123.456', 'default', 'slack:G123:123.456', now() + interval '1 hour', now() + interval '1 hour')",
    )
    .execute(&pool)
    .await
    .unwrap();
    run_migrations(&pool).await.unwrap();
    let legacy_fallbacks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM watch.session_watches WHERE principal = 'legacy' AND fallback_at IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy_fallbacks, 0);
    let migrated: Vec<String> = sqlx::query_scalar(
        "SELECT resource_key FROM watch.session_watches WHERE principal = 'legacy' ORDER BY resource_key COLLATE \"C\"",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        migrated,
        [
            "slack:thread:C123:123.456000",
            "slack:thread:G123:123.456000",
            "slack:thread:c123:123.456",
        ]
    );

    let store = WatchStore::new(pool);
    let mut input = ClaimWatchInput {
        principal: "test".into(),
        resource_key: "slack:thread:C999:8.1".into(),
        role: "default".into(),
        thread_key: "slack:C999:8.100000".into(),
        requester_id: None,
        head_sha: None,
        cursor: Some("9.9".into()),
        ttl_seconds: None,
        fallback_seconds: None,
    };
    let watch = store.claim(&input).await.unwrap();
    assert_eq!(watch.fallback_seconds, None);
    assert_eq!(watch.fallback_at, None);
    assert_eq!(store.prepare_due_dispatches(10).await.unwrap(), 0);

    // Explicitly passing fallback_seconds: 0 also keeps periodic fallback disabled.
    input.fallback_seconds = Some(0);
    let zero_fallback = store.claim(&input).await.unwrap();
    assert_eq!(zero_fallback.fallback_seconds, None);
    assert_eq!(zero_fallback.fallback_at, None);
    input.fallback_seconds = None;

    // Opting into periodic fallback schedules and dispatches `watch.fallback` when due,
    // re-arms with the watch's configured interval, and can be disabled again via patch(0).
    let with_fallback = store
        .patch(
            "test",
            &watch.id,
            &PatchWatchInput {
                fallback_seconds: Some(120),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(with_fallback.fallback_seconds, Some(120));
    assert!(with_fallback.fallback_at.is_some());
    sqlx::query(
        "UPDATE watch.session_watches SET fallback_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(&watch.id)
    .execute(store.pool())
    .await
    .unwrap();
    let fallback_dispatch = dispatch(&store).await;
    assert_eq!(fallback_dispatch.kinds, vec![SignalKind::FALLBACK]);
    complete(&store, &fallback_dispatch).await;
    let disabled_fallback = store
        .patch(
            "test",
            &watch.id,
            &PatchWatchInput {
                fallback_seconds: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(disabled_fallback.fallback_seconds, None);
    assert_eq!(disabled_fallback.fallback_at, None);
    let reply = json!({
        "kind": "slack.message", "kinds": ["slack.message"],
        "resource_key": input.resource_key, "cursor": "10.1", "debounce_seconds": 0
    });
    let mut echo = reply.clone();
    echo["origin_thread_key"] = json!(input.thread_key);
    assert_eq!(signal(&store, echo).await, 0);
    assert_eq!(signal(&store, reply.clone()).await, 1);

    let invalid_patch = PatchWatchInput {
        cursor: Some("2026-12-10T22:00:00Z".into()),
        ..Default::default()
    };
    assert!(matches!(
        store.patch("test", &watch.id, &invalid_patch).await,
        Err(WatchError::InvalidCursor(_))
    ));
    let patch = PatchWatchInput {
        cursor: Some("10.2".into()),
        ..Default::default()
    };
    let patched = store.patch("test", &watch.id, &patch).await.unwrap();
    input.cursor = patch.cursor;
    let claimed = store.claim(&input).await.unwrap();
    assert_eq!(claimed.pending_kinds.len(), 1);
    assert_eq!(claimed.pending_kinds, patched.pending_kinds);
    assert_eq!(claimed.not_before, patched.not_before);

    let first = dispatch(&store).await;
    assert_eq!(first.since_cursor.as_deref(), Some("9.900000"));
    assert_eq!(first.target_cursor.as_deref(), Some("10.100000"));
    assert_eq!(first.kinds.len(), 1);
    assert_eq!(signal(&store, reply.clone()).await, 0);
    store
        .mark_failed_or_retry(
            &first.id,
            &first.watch_id,
            first.lease_token.as_deref().unwrap(),
            "failed",
            first.attempts,
            1,
            false,
        )
        .await
        .unwrap();
    let resumed = store
        .patch(
            "test",
            &watch.id,
            &PatchWatchInput {
                resume: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(resumed.cursor, watch.cursor);
    assert_eq!(signal(&store, reply.clone()).await, 1);
    let retried = dispatch(&store).await;
    assert_eq!(retried.since_cursor, first.since_cursor);
    complete(&store, &retried).await;
    assert_eq!(signal(&store, reply).await, 0);
    let list = store
        .list_for_thread("test", &input.thread_key)
        .await
        .unwrap();
    assert_eq!(list[0].cursor, retried.target_cursor);

    let linear_key = "linear:issue:550e8400-e29b-41d4-a716-446655440000";
    input.resource_key = "Linear:Issue:550E8400-E29B-41D4-A716-446655440000".into();
    input.cursor = Some("2026-12-10T22:00:01Z".into());
    let linear = store.claim(&input).await.unwrap();
    let event = |kind, ts: &str| {
        json!({
            "kind": kind, "resource_key": linear_key,
            "cursor": format!("2026-12-10T22:00:{ts}Z"), "debounce_seconds": 0
        })
    };
    assert_eq!(signal(&store, event("linear.issue_closed", "00")).await, 0);
    assert_eq!(signal(&store, event("linear.issue_closed", "01")).await, 1);
    assert_eq!(
        signal(
            &store,
            json!({
                "kind": "linear.status_changed",
                "kinds": ["linear.assignee_changed", "linear.status_changed"],
                "resource_key": linear_key,
                "cursor": "2026-12-10T22:00:02Z",
                "debounce_seconds": 0
            })
        )
        .await,
        1
    );
    assert_eq!(signal(&store, event("linear.issue_closed", "01")).await, 0);
    let reopened = dispatch(&store).await;
    assert!(!reopened.terminal);
    assert!(reopened.kinds.len() >= 2);
    complete(&store, &reopened).await;

    assert_eq!(signal(&store, event("linear.issue_closed", "03")).await, 1);
    let close = dispatch(&store).await;
    assert!(close.terminal);
    store
        .mark_failed_or_retry(
            &close.id,
            &close.watch_id,
            close.lease_token.as_deref().unwrap(),
            "execution failed",
            close.attempts,
            5,
            true,
        )
        .await
        .unwrap();
    let active = store
        .list_for_principal("test", Some(linear_key))
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(active.status, WatchStatus::Active);
    assert_eq!(active.id, linear.id);
    assert_eq!(active.cursor, reopened.target_cursor);
    assert_eq!(signal(&store, event("linear.issue_closed", "03")).await, 1);
    let close = dispatch(&store).await;
    complete(&store, &close).await;
    assert!(
        store
            .list_for_principal("test", Some(linear_key))
            .await
            .unwrap()
            .is_empty()
    );
}
