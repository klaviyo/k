//! HTTP handlers and background dispatcher for embedded `centaur-watch`.

use std::time::Duration;

use async_trait::async_trait;
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use centaur_console_db::{
    ConsoleUserStatus, decode_oid, find_console_user, find_principal, slack_channels,
};
use centaur_session_core::{MessageRole, SessionMessageInput, SessionStatus, ThreadKey};
use centaur_session_runtime::{ExecuteSessionInput, SessionRuntime, SessionRuntimeError};
use centaur_session_sqlx::SessionStoreError;
use centaur_watch::{
    AllowAllAuthorizer, ClaimWatchInput, DEFAULT_BUSY_DEFER_SECS, DEFAULT_DISPATCH_LEASE_SECS,
    DEFAULT_MAX_ATTEMPTS, DEFAULT_ROLE, DispatchPhase, InboundSignal, PatchWatchInput,
    ResourceAuthorizer, SessionWatch, WatchDispatch, WatchError, WatchStore, format_wake_prompt,
    format_wake_summary, normalize_resource_key,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Row};
use tracing::{debug, info, warn};

use crate::{
    ApiError, AppState,
    auth::{AuthenticatedCaller, CallerClass},
    slack_proxy::has_public_slack_history,
};

const DISPATCH_TICK_INTERVAL: Duration = Duration::from_secs(3);
const SUBMITTED_RECHECK_SECS: i64 = 10;
const PREPARE_BATCH_LIMIT: i64 = 20;
const CLAIM_BATCH_LIMIT: i64 = 10;

#[derive(Debug, Deserialize)]
pub(crate) struct ClaimWatchRequest {
    pub(crate) resource_key: String,
    #[serde(default)]
    pub(crate) role: Option<String>,
    #[serde(default)]
    pub(crate) head_sha: Option<String>,
    #[serde(default)]
    pub(crate) cursor: Option<String>,
    #[serde(default)]
    pub(crate) ttl_seconds: Option<i64>,
    #[serde(default)]
    pub(crate) fallback_seconds: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct PatchWatchRequest {
    #[serde(default)]
    pub(crate) head_sha: Option<String>,
    #[serde(default)]
    pub(crate) cursor: Option<String>,
    #[serde(default)]
    pub(crate) ttl_seconds: Option<i64>,
    #[serde(default)]
    pub(crate) fallback_seconds: Option<i64>,
    #[serde(default)]
    pub(crate) resume: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct WatchResponse {
    pub(crate) ok: bool,
    pub(crate) watch: SessionWatch,
}

#[derive(Debug, Serialize)]
pub(crate) struct WatchListResponse {
    pub(crate) ok: bool,
    pub(crate) watches: Vec<SessionWatch>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SignalResponse {
    pub(crate) ok: bool,
    pub(crate) matched_watches: u64,
}

/// Frozen turn input persisted in `watch.watch_dispatches.prepared_input` before
/// submitting to the runtime so retries across crashes or deploys always produce
/// a bit-identical prompt digest (preventing `nanocode` brain 409 conflicts).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FrozenWakeInput {
    prompt: String,
    summary: String,
    input_line: String,
}

impl FrozenWakeInput {
    fn build(dispatch: &WatchDispatch) -> Self {
        let prompt = format_wake_prompt(
            &dispatch.resource_key,
            &dispatch.role,
            &dispatch.kinds,
            dispatch.terminal,
            dispatch.since_cursor.as_deref(),
        );
        let summary = format_wake_summary(&dispatch.resource_key, &dispatch.role, &dispatch.kinds);
        let input_line = json!({
            "type": "user",
            "thread_key": dispatch.thread_key,
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "text",
                        "text": prompt,
                    }
                ]
            }
        })
        .to_string();
        Self {
            prompt,
            summary,
            input_line,
        }
    }
}

struct ConsoleResourceAuthorizer<'a>(Option<&'a PgPool>);

#[async_trait]
impl ResourceAuthorizer for ConsoleResourceAuthorizer<'_> {
    async fn authorize_claim(
        &self,
        principal: &str,
        resource_key: &str,
        thread_key: &str,
    ) -> Result<(), WatchError> {
        let Some(console_db) = self.0 else {
            return AllowAllAuthorizer
                .authorize_claim(principal, resource_key, thread_key)
                .await;
        };
        let resource_key = normalize_resource_key(resource_key)?;
        let Some((channel, _)) = resource_key
            .strip_prefix("slack:thread:")
            .and_then(|key| key.split_once(':'))
        else {
            return Ok(());
        };

        if ThreadKey::parse(thread_key).is_ok_and(|key| key.slack_channel_id() == Some(channel)) {
            return Ok(());
        }
        if let Some(principal_id) = decode_oid("prn", principal) {
            let grants = slack_channels(console_db, principal_id, None)
                .await
                .map_err(|error| WatchError::Authorization(error.to_string()))?;
            if grants.history.iter().any(|granted| granted == channel) {
                return Ok(());
            }
        }
        if channel.starts_with('C')
            && has_public_slack_history(channel)
                .await
                .map_err(|error| WatchError::Authorization(error.to_string()))?
        {
            return Ok(());
        }
        Err(WatchError::Unauthorized(
            "session has no history access to the watched Slack channel".into(),
        ))
    }
}

/// `POST /api/internal/watch/signals`
pub(crate) async fn ingest_watch_signal(
    State(state): State<AppState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    Json(signal): Json<InboundSignal>,
) -> Result<Json<SignalResponse>, ApiError> {
    if caller.class() == CallerClass::Ingress {
        let namespace = caller.watch_signal_namespace();
        let wrong_resource = signal.resource_key.as_deref().is_some_and(|key| {
            !key.trim().split_once(':').is_some_and(|(provider, _)| {
                namespace.is_some_and(|allowed| provider.eq_ignore_ascii_case(allowed))
            })
        });
        if wrong_resource
            || signal
                .effective_kinds()
                .iter()
                .any(|kind| Some(kind.namespace()) != namespace)
            || (signal.resource_key.is_none() && namespace != Some("github"))
        {
            return Err(ApiError::Forbidden(
                "signal is outside the caller's ingress namespace".into(),
            ));
        }
    }
    let pool = state.pool()?;
    let store = WatchStore::new(pool);
    let result = store.apply_signal(&signal).await?;
    Ok(Json(SignalResponse {
        ok: true,
        matched_watches: result.matched_watches,
    }))
}

/// `PUT /api/session/{thread_key}/watches`
pub(crate) async fn claim_session_watch(
    State(state): State<AppState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    Path(raw_thread_key): Path<String>,
    Json(request): Json<ClaimWatchRequest>,
) -> Result<Json<WatchResponse>, ApiError> {
    let thread_key = ThreadKey::try_from(raw_thread_key)?;
    if !thread_key.as_str().starts_with("slack:") {
        return Err(ApiError::BadRequest(
            "session watches are currently supported only for Slack sessions".into(),
        ));
    }
    let (principal, requester_id) =
        resolve_session_owner(&state, &caller, &thread_key, true).await?;
    let pool = state.pool()?;

    ConsoleResourceAuthorizer(state.console_db_optional().as_ref())
        .authorize_claim(&principal, &request.resource_key, thread_key.as_str())
        .await?;

    let store = WatchStore::new(pool);
    let watch = store
        .claim(&ClaimWatchInput {
            principal,
            resource_key: request.resource_key,
            role: request.role.unwrap_or_else(|| DEFAULT_ROLE.to_owned()),
            thread_key: thread_key.into_string(),
            requester_id,
            head_sha: request.head_sha,
            cursor: request.cursor,
            ttl_seconds: request.ttl_seconds,
            fallback_seconds: request.fallback_seconds,
        })
        .await?;

    Ok(Json(WatchResponse { ok: true, watch }))
}

/// `GET /api/session/{thread_key}/watches`
pub(crate) async fn list_session_watches(
    State(state): State<AppState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    Path(raw_thread_key): Path<String>,
) -> Result<Json<WatchListResponse>, ApiError> {
    let thread_key = ThreadKey::try_from(raw_thread_key)?;
    let (principal, _) = resolve_session_owner(&state, &caller, &thread_key, false).await?;
    let pool = state.pool()?;
    let store = WatchStore::new(pool);
    let watches = store
        .list_for_thread(&principal, thread_key.as_str())
        .await?;
    Ok(Json(WatchListResponse { ok: true, watches }))
}

/// `PATCH /api/session/{thread_key}/watches/{watch_id}`
pub(crate) async fn patch_session_watch(
    State(state): State<AppState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    Path((raw_thread_key, watch_id)): Path<(String, String)>,
    Json(request): Json<PatchWatchRequest>,
) -> Result<Json<WatchResponse>, ApiError> {
    let thread_key = ThreadKey::try_from(raw_thread_key)?;
    let (principal, _) = resolve_session_owner(&state, &caller, &thread_key, true).await?;
    let pool = state.pool()?;
    let store = WatchStore::new(pool);
    let watch = store
        .patch(
            &principal,
            &watch_id,
            &PatchWatchInput {
                head_sha: request.head_sha,
                cursor: request.cursor,
                ttl_seconds: request.ttl_seconds,
                fallback_seconds: request.fallback_seconds,
                resume: request.resume,
            },
        )
        .await?;
    Ok(Json(WatchResponse { ok: true, watch }))
}

/// `DELETE /api/session/{thread_key}/watches/{watch_id}`
pub(crate) async fn release_session_watch(
    State(state): State<AppState>,
    Extension(caller): Extension<AuthenticatedCaller>,
    Path((raw_thread_key, watch_id)): Path<(String, String)>,
) -> Result<Json<WatchResponse>, ApiError> {
    let thread_key = ThreadKey::try_from(raw_thread_key)?;
    let (principal, _) = resolve_session_owner(&state, &caller, &thread_key, true).await?;
    let pool = state.pool()?;
    let store = WatchStore::new(pool);
    let watch = store.release(&principal, &watch_id).await?;
    Ok(Json(WatchResponse { ok: true, watch }))
}

/// Verifies that `thread_key` exists, belongs to `caller` (for sandbox / Code Mode
/// principals), and (when Console DB is configured) its linked Console user is active.
async fn resolve_session_owner(
    state: &AppState,
    caller: &AuthenticatedCaller,
    thread_key: &ThreadKey,
    require_unarchived: bool,
) -> Result<(String, Option<String>), ApiError> {
    let runtime = state.runtime()?;
    let session = runtime.session(thread_key).await?;
    if require_unarchived && session.status == SessionStatus::Archived {
        return Err(ApiError::BadRequest(
            "cannot manage watches on an archived session".to_owned(),
        ));
    }

    let Some(session_principal) = session
        .iron_control_principal
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Err(ApiError::BadRequest(
            "session has no principal bound".to_owned(),
        ));
    };

    if caller.class() == CallerClass::Principal {
        let Some(caller_principal) = caller.principal_subject() else {
            return Err(ApiError::Forbidden(
                "sandbox token is missing principal subject".to_owned(),
            ));
        };
        if caller_principal != session_principal {
            return Err(ApiError::Forbidden(
                "caller principal does not own this session".to_owned(),
            ));
        }
    }

    let requester_id = verify_console_principal_active(
        state.console_db_optional().as_ref(),
        session_principal,
        None,
    )
    .await?;

    Ok((session_principal.to_owned(), requester_id))
}

/// Verifies that a Console principal (and any linked or snapshotted requester user)
/// still exists and is active. Returns the linked Console user ID when present.
async fn verify_console_principal_active(
    console_db: Option<&PgPool>,
    principal_oid: &str,
    expected_requester_id: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let Some(console_db) = console_db else {
        return Ok(expected_requester_id.map(ToOwned::to_owned));
    };

    if let Some(raw_user_id) = expected_requester_id
        && let Ok(user_id) = raw_user_id.parse::<i64>()
    {
        let user = find_console_user(console_db, user_id)
            .await
            .map_err(|error| ApiError::Internal(format!("console user lookup failed: {error}")))?;
        match user {
            Some(user) if user.status == ConsoleUserStatus::Active => {}
            _ => {
                return Err(ApiError::Forbidden(
                    "watch requester account is no longer active".to_owned(),
                ));
            }
        }
    }

    let Some(principal_id) = decode_oid("prn", principal_oid) else {
        return Ok(expected_requester_id.map(ToOwned::to_owned));
    };
    let Some(principal) = find_principal(console_db, principal_id)
        .await
        .map_err(|error| ApiError::Internal(format!("console principal lookup failed: {error}")))?
    else {
        return Err(ApiError::Forbidden(
            "session principal no longer exists".to_owned(),
        ));
    };

    if let Some(user_id) = principal.console_user_id {
        let user = find_console_user(console_db, user_id)
            .await
            .map_err(|error| ApiError::Internal(format!("console user lookup failed: {error}")))?;
        match user {
            Some(user) if user.status == ConsoleUserStatus::Active => {
                return Ok(Some(user_id.to_string()));
            }
            _ => {
                return Err(ApiError::Forbidden(
                    "session requester account is not active".to_owned(),
                ));
            }
        }
    }

    Ok(expected_requester_id.map(ToOwned::to_owned))
}

/// Spawns the background watch dispatcher loop inside `centaur-api-server`.
///
/// Multi-replica safe via PostgreSQL `FOR UPDATE SKIP LOCKED` and single-flight
/// partial unique index on `watch.watch_dispatches`.
pub fn spawn_watch_dispatcher(pool: PgPool, console_db: Option<PgPool>, runtime: SessionRuntime) {
    tokio::spawn(async move {
        let store = WatchStore::new(pool);
        let mut ticker = tokio::time::interval(DISPATCH_TICK_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        info!("centaur-watch dispatcher started");

        loop {
            ticker.tick().await;
            if let Err(error) = run_watch_dispatch_tick(&store, console_db.as_ref(), &runtime).await
            {
                warn!(%error, "centaur-watch dispatch tick failed");
            }
        }
    });
}

async fn run_watch_dispatch_tick(
    store: &WatchStore,
    console_db: Option<&PgPool>,
    runtime: &SessionRuntime,
) -> Result<(), centaur_watch::WatchError> {
    let reaped = store.reap_expired_and_archived().await?;
    if reaped > 0 {
        debug!(reaped, "reaped expired or archived session watches");
    }

    let prepared = store.prepare_due_dispatches(PREPARE_BATCH_LIMIT).await?;
    if prepared > 0 {
        debug!(prepared, "prepared due watch dispatches");
    }

    let claimed = store
        .claim_pending_dispatches(CLAIM_BATCH_LIMIT, DEFAULT_DISPATCH_LEASE_SECS)
        .await?;

    for dispatch in claimed {
        process_dispatch(store, console_db, runtime, dispatch).await;
    }
    Ok(())
}

async fn process_dispatch(
    store: &WatchStore,
    console_db: Option<&PgPool>,
    runtime: &SessionRuntime,
    dispatch: WatchDispatch,
) {
    let Some(lease_token) = dispatch.lease_token.clone() else {
        return;
    };

    let thread_key = match ThreadKey::parse(&dispatch.thread_key) {
        Ok(key) => key,
        Err(error) => {
            let _ = store
                .expire_watch_and_fail_dispatch(
                    &dispatch.watch_id,
                    &dispatch.id,
                    &lease_token,
                    &format!("invalid thread_key: {error}"),
                )
                .await;
            return;
        }
    };

    match dispatch.phase {
        DispatchPhase::Submitted => {
            reconcile_submitted_dispatch(store, runtime, &thread_key, &dispatch, &lease_token)
                .await;
        }
        DispatchPhase::Prepared => {
            submit_prepared_dispatch(
                store,
                console_db,
                runtime,
                &thread_key,
                &dispatch,
                &lease_token,
            )
            .await;
        }
        DispatchPhase::Completed | DispatchPhase::Failed | DispatchPhase::Delivered => {}
    }
}

async fn reconcile_submitted_dispatch(
    store: &WatchStore,
    runtime: &SessionRuntime,
    thread_key: &ThreadKey,
    dispatch: &WatchDispatch,
    lease_token: &str,
) {
    let Some(execution_id) = dispatch.execution_id.as_deref() else {
        let _ = store
            .mark_failed_or_retry(
                &dispatch.id,
                &dispatch.watch_id,
                lease_token,
                "submitted dispatch is missing execution_id",
                dispatch.attempts,
                DEFAULT_MAX_ATTEMPTS,
                true,
            )
            .await;
        return;
    };

    let session = match runtime.session(thread_key).await {
        Ok(session) => session,
        Err(SessionRuntimeError::Store(SessionStoreError::NotFound { .. })) => {
            let _ = store
                .expire_watch_and_fail_dispatch(
                    &dispatch.watch_id,
                    &dispatch.id,
                    lease_token,
                    "session no longer exists",
                )
                .await;
            return;
        }
        Err(error) => {
            warn!(
                dispatch_id = %dispatch.id,
                %error,
                "transient error loading session while reconciling watch dispatch"
            );
            let _ = store
                .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                .await;
            return;
        }
    };

    // Check nanocode brain first when applicable.
    match runtime
        .is_brain_execution_active(thread_key, &session, execution_id)
        .await
    {
        Ok(Some(true)) => {
            let _ = store
                .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                .await;
            return;
        }
        Ok(Some(false)) => {
            let outcome = tokio::time::timeout(Duration::from_secs(5), async {
                let events = runtime
                    .stream_events(thread_key, 0, Some(execution_id))
                    .await?;
                futures_util::pin_mut!(events);
                while let Some(event) = events.next().await {
                    let event = event?;
                    match event.event_type.as_str() {
                        "session.execution_completed" => return Ok(Some(Ok(()))),
                        "session.execution_failed" | "session.execution_cancelled" => {
                            let reason =
                                event.payload["error"].as_str().unwrap_or(&event.event_type);
                            return Ok(Some(Err(reason.to_owned())));
                        }
                        _ => {}
                    }
                }
                Ok::<_, SessionRuntimeError>(None)
            })
            .await;

            match outcome {
                Ok(Ok(Some(Ok(())))) => {
                    let _ = store.mark_completed(&dispatch.id, lease_token).await;
                }
                Ok(Ok(Some(Err(reason)))) => {
                    let _ = store
                        .mark_failed_or_retry(
                            &dispatch.id,
                            &dispatch.watch_id,
                            lease_token,
                            &reason,
                            dispatch.attempts,
                            DEFAULT_MAX_ATTEMPTS,
                            true,
                        )
                        .await;
                }
                _ => {
                    let _ = store
                        .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                        .await;
                }
            }
            return;
        }
        Err(error) => {
            warn!(
                dispatch_id = %dispatch.id,
                execution_id,
                %error,
                "transient brain error reconciling watch dispatch"
            );
            let _ = store
                .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                .await;
            return;
        }
        Ok(None) => {}
    }

    // Sandbox-backed session: check `public.session_executions`.
    let row =
        sqlx::query("SELECT status, error FROM public.session_executions WHERE execution_id = $1")
            .bind(execution_id)
            .fetch_optional(store.pool())
            .await;

    match row {
        Ok(Some(row)) => {
            let status: String = row.try_get("status").unwrap_or_default();
            let err_msg: Option<String> = row.try_get("error").ok().flatten();
            match status.as_str() {
                "queued" | "running" => {
                    let _ = store
                        .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                        .await;
                }
                "completed" => {
                    let _ = store.mark_completed(&dispatch.id, lease_token).await;
                }
                other => {
                    let reason =
                        err_msg.unwrap_or_else(|| format!("execution ended with status '{other}'"));
                    let _ = store
                        .mark_failed_or_retry(
                            &dispatch.id,
                            &dispatch.watch_id,
                            lease_token,
                            &reason,
                            dispatch.attempts,
                            DEFAULT_MAX_ATTEMPTS,
                            true,
                        )
                        .await;
                }
            }
        }
        Ok(None) => {
            let _ = store
                .mark_failed_or_retry(
                    &dispatch.id,
                    &dispatch.watch_id,
                    lease_token,
                    "execution row not found",
                    dispatch.attempts,
                    DEFAULT_MAX_ATTEMPTS,
                    true,
                )
                .await;
        }
        Err(error) => {
            warn!(
                dispatch_id = %dispatch.id,
                execution_id,
                %error,
                "database error checking execution status for watch dispatch"
            );
            let _ = store
                .recheck_submitted_later(&dispatch.id, lease_token, SUBMITTED_RECHECK_SECS)
                .await;
        }
    }
}

async fn submit_prepared_dispatch(
    store: &WatchStore,
    console_db: Option<&PgPool>,
    runtime: &SessionRuntime,
    thread_key: &ThreadKey,
    dispatch: &WatchDispatch,
    lease_token: &str,
) {
    let session = match runtime.session(thread_key).await {
        Ok(session) => session,
        Err(SessionRuntimeError::Store(SessionStoreError::NotFound { .. })) => {
            let _ = store
                .expire_watch_and_fail_dispatch(
                    &dispatch.watch_id,
                    &dispatch.id,
                    lease_token,
                    "target session no longer exists",
                )
                .await;
            return;
        }
        Err(error) => {
            let _ = store
                .mark_failed_or_retry(
                    &dispatch.id,
                    &dispatch.watch_id,
                    lease_token,
                    &format!("failed to load session: {error}"),
                    dispatch.attempts,
                    DEFAULT_MAX_ATTEMPTS,
                    false,
                )
                .await;
            return;
        }
    };

    if session.status == SessionStatus::Archived {
        let _ = store
            .expire_watch_and_fail_dispatch(
                &dispatch.watch_id,
                &dispatch.id,
                lease_token,
                "target session is archived",
            )
            .await;
        return;
    }

    if session.iron_control_principal.as_deref() != Some(dispatch.principal.as_str()) {
        let _ = store
            .expire_watch_and_fail_dispatch(
                &dispatch.watch_id,
                &dispatch.id,
                lease_token,
                "session principal no longer matches watch principal",
            )
            .await;
        return;
    }

    let authorization = async {
        verify_console_principal_active(
            console_db,
            &dispatch.principal,
            dispatch.requester_id.as_deref(),
        )
        .await?;
        ConsoleResourceAuthorizer(console_db)
            .authorize_claim(
                &dispatch.principal,
                &dispatch.resource_key,
                thread_key.as_str(),
            )
            .await?;
        Ok::<(), ApiError>(())
    }
    .await;
    if let Err(error) = authorization {
        match error {
            ApiError::Forbidden(reason) => {
                let _ = store
                    .expire_watch_and_fail_dispatch(
                        &dispatch.watch_id,
                        &dispatch.id,
                        lease_token,
                        &reason,
                    )
                    .await;
            }
            other => {
                let _ = store
                    .mark_failed_or_retry(
                        &dispatch.id,
                        &dispatch.watch_id,
                        lease_token,
                        &format!("console verification error: {other}"),
                        dispatch.attempts,
                        DEFAULT_MAX_ATTEMPTS,
                        false,
                    )
                    .await;
            }
        }
        return;
    }

    // Defer cleanly if the session already has an active turn (sandbox or nanocode brain).
    match runtime.active_execution_id(thread_key, &session).await {
        Ok(Some(_)) => {
            let _ = store
                .defer_busy(&dispatch.id, lease_token, DEFAULT_BUSY_DEFER_SECS)
                .await;
            return;
        }
        Ok(None) => {}
        Err(error) => {
            let _ = store
                .mark_failed_or_retry(
                    &dispatch.id,
                    &dispatch.watch_id,
                    lease_token,
                    &format!("failed checking active execution: {error}"),
                    dispatch.attempts,
                    DEFAULT_MAX_ATTEMPTS,
                    false,
                )
                .await;
            return;
        }
    }

    // Freeze prepared_input before submission so retries send identical prompts.
    let frozen: FrozenWakeInput = match dispatch
        .prepared_input
        .as_ref()
        .and_then(|value| serde_json::from_value::<FrozenWakeInput>(value.clone()).ok())
    {
        Some(existing) => existing,
        None => {
            let fresh = FrozenWakeInput::build(dispatch);
            let encoded = match serde_json::to_value(&fresh) {
                Ok(value) => value,
                Err(error) => {
                    let _ = store
                        .mark_failed_or_retry(
                            &dispatch.id,
                            &dispatch.watch_id,
                            lease_token,
                            &format!("failed to serialize frozen input: {error}"),
                            dispatch.attempts,
                            DEFAULT_MAX_ATTEMPTS,
                            false,
                        )
                        .await;
                    return;
                }
            };
            if let Err(error) = store
                .freeze_prepared_input(&dispatch.id, lease_token, &encoded)
                .await
            {
                warn!(
                    dispatch_id = %dispatch.id,
                    %error,
                    "failed to persist frozen prepared_input before submit"
                );
                return;
            }
            fresh
        }
    };

    let kinds: Vec<&str> = dispatch.kinds.iter().map(|k| k.as_str()).collect();
    let wake_metadata = json!({
        "source": "centaur.watch",
        "action": "watch_wake",
        "watch_id": dispatch.watch_id,
        "dispatch_id": dispatch.id,
        "resource_key": dispatch.resource_key,
        "role": dispatch.role,
        "kinds": kinds,
        "since_cursor": dispatch.since_cursor,
        "summary": frozen.summary,
    });

    let idempotency_key = format!("watch:{}", dispatch.id);
    match runtime
        .enqueue_session_execution(
            thread_key,
            ExecuteSessionInput {
                idempotency_key: Some(idempotency_key.clone()),
                metadata: Some(wake_metadata.clone()),
                input_lines: vec![frozen.input_line],
                idle_timeout_ms: None,
                max_duration_ms: None,
            },
        )
        .await
    {
        Ok(execution) => {
            // Record a durable, non-steering system summary message in the session transcript.
            let msg = SessionMessageInput {
                client_message_id: Some(idempotency_key),
                role: MessageRole::System,
                parts: vec![json!({ "type": "text", "text": frozen.summary })],
                metadata: wake_metadata,
            };
            if let Err(error) = runtime
                .record_messages_without_steering(thread_key, &[msg])
                .await
            {
                warn!(
                    dispatch_id = %dispatch.id,
                    thread_key = %thread_key,
                    %error,
                    "failed to record watch wake system message (execution already submitted)"
                );
            }

            if let Err(error) = store
                .mark_submitted(&dispatch.id, lease_token, &execution.execution_id)
                .await
            {
                warn!(
                    dispatch_id = %dispatch.id,
                    execution_id = %execution.execution_id,
                    %error,
                    "failed to mark watch dispatch submitted"
                );
            } else {
                info!(
                    watch_id = %dispatch.watch_id,
                    dispatch_id = %dispatch.id,
                    thread_key = %thread_key,
                    execution_id = %execution.execution_id,
                    resource_key = %dispatch.resource_key,
                    "submitted watch wake execution"
                );
            }
        }
        Err(SessionRuntimeError::Store(SessionStoreError::ExecutionActive { .. })) => {
            let _ = store
                .defer_busy(&dispatch.id, lease_token, DEFAULT_BUSY_DEFER_SECS)
                .await;
        }
        Err(SessionRuntimeError::ShuttingDown) => {
            let _ = store
                .defer_busy(&dispatch.id, lease_token, DEFAULT_BUSY_DEFER_SECS)
                .await;
        }
        Err(error) => {
            warn!(
                watch_id = %dispatch.watch_id,
                dispatch_id = %dispatch.id,
                thread_key = %thread_key,
                %error,
                "failed to submit watch wake execution"
            );
            let _ = store
                .mark_failed_or_retry(
                    &dispatch.id,
                    &dispatch.watch_id,
                    lease_token,
                    &error.to_string(),
                    dispatch.attempts,
                    DEFAULT_MAX_ATTEMPTS,
                    false,
                )
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode, header},
    };
    use centaur_watch::{DispatchPhase, GithubSignalKind, SignalKind};
    use serde_json::Value;
    use time::OffsetDateTime;
    use tower::ServiceExt;

    use super::*;
    use crate::{ApiAuthConfig, AppState, build_router_with_app_state};

    #[tokio::test]
    async fn slack_watch_authorization_isolates_private_channels_and_dms() {
        // A non-Console principal has no history grants; this pool must never be queried.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let authorizer = ConsoleResourceAuthorizer(Some(&pool));

        for (resource, own_session, other_session) in [
            (
                "slack:thread:D123:123.456",
                "slack:D123:",
                "slack:D1234:123.456",
            ),
            (
                "Slack:Thread:d123:123.456",
                "slack:bot:helper:D123:",
                "slack:bot:helper:D999:123.456",
            ),
            (
                "slack:thread:G123:123.456",
                "slack:bot:helper:G123:123.456",
                "slack:G124:123.456",
            ),
        ] {
            authorizer
                .authorize_claim("local", resource, own_session)
                .await
                .unwrap();
            assert!(matches!(
                authorizer
                    .authorize_claim("local", resource, other_session)
                    .await,
                Err(WatchError::Unauthorized(_))
            ));
        }
    }

    #[test]
    fn frozen_wake_input_is_deterministic_and_roundtrips() {
        let now = OffsetDateTime::now_utc();
        let dispatch = WatchDispatch {
            id: "wd_test".to_owned(),
            watch_id: "wat_test".to_owned(),
            thread_key: "slack:C123:123.456".to_owned(),
            principal: "prn_alice".to_owned(),
            requester_id: Some("42".to_owned()),
            resource_key: "github:pr:org/repo#99".to_owned(),
            role: "pr-shepherd".to_owned(),
            kinds: vec![
                SignalKind::Github(GithubSignalKind::Comment),
                SignalKind::Github(GithubSignalKind::CiFailed),
            ],
            terminal: false,
            since_cursor: None,
            target_cursor: None,
            prepared_input: None,
            execution_id: None,
            phase: DispatchPhase::Prepared,
            attempts: 0,
            next_try_at: now,
            lease_token: Some("wl_1".to_owned()),
            lease_until: Some(now),
            last_error: None,
            provider_message_id: None,
            delivery_lease_until: None,
            delivered_at: None,
            created_at: now,
            updated_at: now,
        };

        let built = FrozenWakeInput::build(&dispatch);
        let serialized = serde_json::to_value(&built).unwrap();
        let roundtripped: FrozenWakeInput = serde_json::from_value(serialized).unwrap();
        assert_eq!(built, roundtripped);

        let line: Value = serde_json::from_str(&built.input_line).unwrap();
        assert_eq!(line["type"], "user");
        assert_eq!(line["thread_key"], "slack:C123:123.456");
        assert_eq!(line["message"]["role"], "user");
        assert!(
            line["message"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("github.ci_failed, github.comment")
        );
    }

    #[tokio::test]
    async fn watch_routes_enforce_auth_and_platform_scoping() {
        let auth = ApiAuthConfig::testing_with_slack_ingress("slack-key", "jwt-secret")
            .with_test_admin("admin-key");

        // Anonymous rejected on both internal signal and session watch routes.
        for (method, uri, body) in [
            (
                Method::POST,
                "/api/internal/watch/signals",
                r#"{"kind":"github.ci_failed","resource_key":"github:pr:org/repo#1"}"#,
            ),
            (
                Method::PUT,
                "/api/session/slack%3AC123%3A123.456/watches",
                r#"{"resource_key":"github:pr:org/repo#1"}"#,
            ),
            (
                Method::GET,
                "/api/session/slack%3AC123%3A123.456/watches",
                "",
            ),
        ] {
            let response = build_router_with_app_state(AppState::unready(auth.clone()))
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }

        for (token, body, expected) in [
            (
                "slack-key",
                r#"{"kind":"slack.message","resource_key":"slack:thread:C123:123.456"}"#,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "slack-key",
                r#"{"kind":"github.ci_failed","resource_key":"github:pr:org/repo#1"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                "slack-key",
                r#"{"kind":"linear.comment","resource_key":"linear:issue:550e8400-e29b-41d4-a716-446655440000"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                "slack-key",
                r#"{"kind":"slack.message","kinds":["linear.comment"],"resource_key":"slack:thread:C123:123.456"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                "slack-key",
                r#"{"kind":"slack.message","resource_key":"linear:issue:550e8400-e29b-41d4-a716-446655440000"}"#,
                StatusCode::FORBIDDEN,
            ),
            (
                "admin-key",
                r#"{"kind":"github.ci_failed","resource_key":"github:pr:org/repo#1"}"#,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let response = build_router_with_app_state(AppState::unready(auth.clone()))
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/internal/watch/signals")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{body}");
        }

        for (thread, expected) in [
            ("linear%3Aeng-1", StatusCode::BAD_REQUEST),
            ("slack%3AC123%3A123.456", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = build_router_with_app_state(AppState::unready(auth.clone()))
                .oneshot(
                    Request::builder()
                        .method(Method::PUT)
                        .uri(format!("/api/session/{thread}/watches"))
                        .header(header::AUTHORIZATION, "Bearer admin-key")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"resource_key":"linear:issue:550e8400-e29b-41d4-a716-446655440000"}"#,
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{thread}");
        }

        let wrong_platform = build_router_with_app_state(AppState::unready(auth.clone()))
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/session/discord%3A1%3A2/watches")
                    .header(header::AUTHORIZATION, "Bearer slack-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong_platform.status(), StatusCode::FORBIDDEN);

        // Admin can reach both internal signals and session watch routes.
        let admin_list = build_router_with_app_state(AppState::unready(auth))
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/session/slack%3AC123%3A123.456/watches")
                    .header(header::AUTHORIZATION, "Bearer admin-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin_list.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
