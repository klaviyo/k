//! Postgres-backed store for `watch.session_watches` and `watch.watch_dispatches`.

use std::str::FromStr;

use sqlx::{PgPool, Row, postgres::PgRow};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::domain::{
    ClaimWatchInput, DispatchPhase, InboundSignal, PatchWatchInput, SessionWatch,
    SignalApplyResult, SignalKind, WatchDispatch, WatchError, WatchStatus, normalize_cursor,
    normalize_cursor_for_resource, normalize_head_sha, normalize_repo, normalize_resource_key,
    normalize_role, validate_fallback_seconds, validate_ttl_seconds,
};

macro_rules! watch_columns {
    () => {
        "id, principal, resource_key, role, thread_key, requester_id, status, head_sha, \
         cursor, pending_cursor, pending_kinds, expire_on_dispatch, not_before, \
         fallback_seconds, fallback_at, expires_at, created_at, updated_at"
    };
}

/// Postgres repository for `centaur-watch`.
#[derive(Debug, Clone)]
pub struct WatchStore {
    pool: PgPool,
}

impl WatchStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Creates or updates a principal-scoped watch on `(principal, resource_key, role)`.
    ///
    /// If an active or paused watch already exists for the same `(principal, resource_key, role)`,
    /// its `thread_key`, `requester_id`, `head_sha`, `fallback_at`, and `expires_at` are refreshed
    /// without silently unpausing a paused watch.
    pub async fn claim(&self, input: &ClaimWatchInput) -> Result<SessionWatch, WatchError> {
        let principal = input.principal.trim();
        if principal.is_empty() {
            return Err(WatchError::Unauthorized("missing principal".into()));
        }
        let thread_key = input.thread_key.trim();
        if thread_key.is_empty() {
            return Err(WatchError::InvalidSignal("missing thread_key".into()));
        }
        let resource_key = normalize_resource_key(&input.resource_key)?;
        let role = normalize_role(&input.role)?;
        let head_sha = input
            .head_sha
            .as_deref()
            .map(normalize_head_sha)
            .transpose()?;
        let cursor = input
            .cursor
            .as_deref()
            .map(|raw| normalize_cursor_for_resource(&resource_key, raw))
            .transpose()?;
        let ttl_secs = validate_ttl_seconds(input.ttl_seconds)?;
        let fallback_seconds = validate_fallback_seconds(input.fallback_seconds)?;

        let now = OffsetDateTime::now_utc();
        let expires_at = now + Duration::seconds(ttl_secs);
        let fallback_at = fallback_seconds.map(|secs| now + Duration::seconds(secs));
        let fallback_seconds_db = fallback_seconds.map(|secs| secs as i32);
        let id = new_watch_id();

        let row = sqlx::query(concat!(
            "INSERT INTO watch.session_watches AS w (
                id, principal, resource_key, role, thread_key, requester_id,
                status, head_sha, cursor, pending_cursor, pending_kinds,
                expire_on_dispatch, not_before, fallback_seconds, fallback_at, expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, 'active', $7, $8, NULL, '{}', false, NULL, $9, $10, $11)
             ON CONFLICT (principal, resource_key, role)
             WHERE status IN ('active', 'paused')
             DO UPDATE SET
                thread_key = EXCLUDED.thread_key,
                requester_id = COALESCE(EXCLUDED.requester_id, w.requester_id),
                head_sha = COALESCE(EXCLUDED.head_sha, w.head_sha),
                cursor = CASE
                    WHEN cardinality(w.pending_kinds) = 0 AND EXCLUDED.cursor IS NOT NULL
                        THEN EXCLUDED.cursor
                    ELSE w.cursor
                END,
                fallback_seconds = EXCLUDED.fallback_seconds,
                fallback_at = EXCLUDED.fallback_at,
                expires_at = EXCLUDED.expires_at,
                updated_at = now()
             RETURNING ",
            watch_columns!()
        ))
        .bind(&id)
        .bind(principal)
        .bind(&resource_key)
        .bind(&role)
        .bind(thread_key)
        .bind(input.requester_id.as_deref())
        .bind(head_sha.as_deref())
        .bind(cursor.as_deref())
        .bind(fallback_seconds_db)
        .bind(fallback_at)
        .bind(expires_at)
        .fetch_one(&self.pool)
        .await?;

        watch_from_row(&row)
    }

    /// Updates `head_sha`, advances `cursor`, extends `expires_at`, or resumes a paused watch owned by `principal`.
    pub async fn patch(
        &self,
        principal: &str,
        watch_id: &str,
        input: &PatchWatchInput,
    ) -> Result<SessionWatch, WatchError> {
        let head_sha = input
            .head_sha
            .as_deref()
            .map(normalize_head_sha)
            .transpose()?;
        let cursor = if let Some(raw) = input.cursor.as_deref() {
            let resource_key: String = sqlx::query_scalar(
                "SELECT resource_key FROM watch.session_watches
                 WHERE id = $1 AND principal = $2 AND status IN ('active', 'paused')",
            )
            .bind(watch_id)
            .bind(principal)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WatchError::NotFound)?;
            Some(normalize_cursor_for_resource(&resource_key, raw)?)
        } else {
            None
        };
        let now = OffsetDateTime::now_utc();
        let expires_at = input
            .ttl_seconds
            .map(|ttl| validate_ttl_seconds(Some(ttl)))
            .transpose()?
            .map(|secs| now + Duration::seconds(secs));
        let update_fallback = input.fallback_seconds.is_some();
        let fallback_seconds = match input.fallback_seconds {
            Some(secs) => validate_fallback_seconds(Some(secs))?,
            None => None,
        };
        let fallback_seconds_db = fallback_seconds.map(|secs| secs as i32);
        let fallback_at = fallback_seconds.map(|secs| now + Duration::seconds(secs));

        let row = sqlx::query(concat!(
            "UPDATE watch.session_watches
             SET head_sha = COALESCE($3, head_sha),
                 cursor = CASE
                     WHEN cardinality(pending_kinds) = 0 AND (
                         cursor IS NULL OR watch.cursor_order_key(resource_key, $6)
                             > watch.cursor_order_key(resource_key, cursor)
                     ) THEN COALESCE($6, cursor)
                     ELSE cursor
                 END,
                 expires_at = COALESCE($4, expires_at),
                 fallback_seconds = CASE WHEN $7 THEN $8 ELSE fallback_seconds END,
                 fallback_at = CASE WHEN $7 THEN $9 ELSE fallback_at END,
                 status = CASE WHEN $5 AND status = 'paused' THEN 'active' ELSE status END,
                 updated_at = now()
             WHERE id = $1
               AND principal = $2
               AND status IN ('active', 'paused')
             RETURNING ",
            watch_columns!()
        ))
        .bind(watch_id)
        .bind(principal)
        .bind(head_sha.as_deref())
        .bind(expires_at)
        .bind(input.resume)
        .bind(cursor.as_deref())
        .bind(update_fallback)
        .bind(fallback_seconds_db)
        .bind(fallback_at)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(WatchError::NotFound)?;

        watch_from_row(&row)
    }

    /// Lists active and paused watches owned by `principal` for a specific session thread.
    pub async fn list_for_thread(
        &self,
        principal: &str,
        thread_key: &str,
    ) -> Result<Vec<SessionWatch>, WatchError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            watch_columns!(),
            " FROM watch.session_watches
             WHERE principal = $1
               AND thread_key = $2
               AND status IN ('active', 'paused')
             ORDER BY created_at ASC"
        ))
        .bind(principal)
        .bind(thread_key)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(watch_from_row).collect()
    }

    /// Lists active and paused watches owned by `principal`, optionally filtered by `resource_key`.
    pub async fn list_for_principal(
        &self,
        principal: &str,
        resource_key: Option<&str>,
    ) -> Result<Vec<SessionWatch>, WatchError> {
        let normalized = resource_key.map(normalize_resource_key).transpose()?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            watch_columns!(),
            " FROM watch.session_watches
             WHERE principal = $1
               AND status IN ('active', 'paused')
               AND ($2::text IS NULL OR resource_key = $2)
             ORDER BY created_at ASC"
        ))
        .bind(principal)
        .bind(normalized.as_deref())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(watch_from_row).collect()
    }

    /// Releases an active or paused watch owned by `principal`.
    ///
    /// Any in-flight `watch.watch_dispatches` row is intentionally left intact so an
    /// already-submitted turn still finishes and delivers its reply to the thread.
    pub async fn release(
        &self,
        principal: &str,
        watch_id: &str,
    ) -> Result<SessionWatch, WatchError> {
        let row = sqlx::query(concat!(
            "UPDATE watch.session_watches
             SET status = 'released',
                 pending_kinds = '{}',
                 pending_cursor = NULL,
                 expire_on_dispatch = false,
                 not_before = NULL,
                 updated_at = now()
             WHERE id = $1
               AND principal = $2
               AND status IN ('active', 'paused')
             RETURNING ",
            watch_columns!()
        ))
        .bind(watch_id)
        .bind(principal)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(WatchError::NotFound)?;
        watch_from_row(&row)
    }

    /// Applies a pointer event to active watches by resource key or GitHub commit SHA.
    /// Waking signals coalesce atomically and use the completed and in-flight watermarks
    /// to suppress replays. Silent syncs update tracking metadata.
    pub async fn apply_signal(
        &self,
        signal: &InboundSignal,
    ) -> Result<SignalApplyResult, WatchError> {
        let head_sha = signal
            .head_sha
            .as_deref()
            .map(normalize_head_sha)
            .transpose()?;
        let resource_key = signal
            .resource_key
            .as_deref()
            .map(normalize_resource_key)
            .transpose()?;
        let cursor = signal
            .cursor
            .as_deref()
            .map(|raw| match resource_key.as_deref() {
                Some(key) => normalize_cursor_for_resource(key, raw),
                None => normalize_cursor(raw),
            })
            .transpose()?;
        let origin_thread_key = signal.origin_thread_key.as_deref();

        if !signal.effective_wake() {
            let resource_key = resource_key.ok_or_else(|| {
                WatchError::InvalidSignal("non-waking sync signal requires resource_key".into())
            })?;
            if head_sha.is_none() && cursor.is_none() {
                return Err(WatchError::InvalidSignal(
                    "non-waking sync signal requires head_sha or cursor".into(),
                ));
            }

            let result = sqlx::query(
                "UPDATE watch.session_watches
                 SET head_sha = COALESCE($1, head_sha),
                     cursor = CASE
                         WHEN cardinality(pending_kinds) = 0 AND (
                             cursor IS NULL OR watch.cursor_order_key(resource_key, $2)
                                 > watch.cursor_order_key(resource_key, cursor)
                         ) THEN COALESCE($2, cursor)
                         ELSE cursor
                     END,
                     updated_at = now()
                 WHERE status = 'active'
                   AND resource_key = $3
                   AND ($4::text IS NULL OR thread_key <> $4)",
            )
            .bind(head_sha.as_deref())
            .bind(cursor.as_deref())
            .bind(&resource_key)
            .bind(origin_thread_key)
            .execute(&self.pool)
            .await?;

            return Ok(SignalApplyResult {
                matched_watches: result.rows_affected(),
            });
        }

        // Commit-level webhooks without PR numbers match active PR watches by repo and SHA.
        let repo_prefix = if resource_key.is_none() {
            let (Some(repo), Some(_)) = (signal.repo.as_deref(), head_sha.as_deref()) else {
                return Err(WatchError::InvalidSignal(
                    "signal must provide either resource_key or (repo, head_sha)".into(),
                ));
            };
            Some(format!("github:pr:{}#", normalize_repo(repo)?))
        } else {
            None
        };

        let kinds: Vec<&str> = signal
            .effective_kinds()
            .iter()
            .map(|kind| kind.as_str())
            .collect();
        let debounce_secs = signal.effective_debounce_secs() as f64;
        let is_terminal = signal.effective_terminal();
        let mut tx = self.pool.begin().await?;

        // Lock watches first so the next statement sees dispatches prepared while ingestion waited.
        let watch_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM watch.session_watches
             WHERE status = 'active'
               AND (resource_key = $1 OR (head_sha = $2 AND left(resource_key, length($3)) = $3))
               AND ($4::text IS NULL OR thread_key <> $4)
             ORDER BY id
             FOR UPDATE",
        )
        .bind(resource_key.as_deref())
        .bind(head_sha.as_deref())
        .bind(repo_prefix.as_deref())
        .bind(origin_thread_key)
        .fetch_all(&mut *tx)
        .await?;

        let result = sqlx::query(
            "WITH watermarks AS (
                SELECT w.id,
                    watch.cursor_order_key(w.resource_key, $6) AS signal_key,
                    watch.cursor_order_key(w.resource_key, w.pending_cursor) AS pending_key,
                    GREATEST(
                        watch.cursor_order_key(w.resource_key, w.cursor),
                        watch.cursor_order_key(w.resource_key, d.target_cursor)
                    ) AS effective_key
                FROM watch.session_watches w
                LEFT JOIN watch.watch_dispatches d
                    ON d.watch_id = w.id AND d.phase IN ('prepared', 'submitted')
                WHERE w.id = ANY($4)
             )
             UPDATE watch.session_watches w
             SET pending_kinds = ARRAY(SELECT DISTINCT unnest(w.pending_kinds || $1::text[])),
                 pending_cursor = CASE
                     WHEN $6::text IS NOT NULL AND (m.pending_key IS NULL OR m.signal_key > m.pending_key)
                         THEN $6
                     ELSE w.pending_cursor
                 END,
                 expire_on_dispatch = CASE
                     WHEN $5 THEN true
                     WHEN m.signal_key > m.pending_key THEN false
                     ELSE w.expire_on_dispatch
                 END,
                 not_before = LEAST(w.not_before, now() + make_interval(secs => $2)),
                 head_sha = COALESCE($3, w.head_sha),
                 updated_at = now()
             FROM watermarks m
             WHERE w.id = m.id
               AND (
                   m.signal_key IS NULL
                   OR ($5 AND (
                       GREATEST(m.effective_key, m.pending_key) IS NULL
                       OR m.signal_key >= GREATEST(m.effective_key, m.pending_key)
                   ))
                   OR (NOT $5 AND (m.effective_key IS NULL OR m.signal_key > m.effective_key))
               )",
        )
        .bind(&kinds)
        .bind(debounce_secs)
        .bind(head_sha.as_deref())
        .bind(&watch_ids)
        .bind(is_terminal)
        .bind(cursor.as_deref())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(SignalApplyResult {
            matched_watches: result.rows_affected(),
        })
    }

    /// Expires watches past their `expires_at` deadline or attached to missing/archived sessions.
    pub async fn reap_expired_and_archived(&self) -> Result<u64, WatchError> {
        let result = sqlx::query(
            "UPDATE watch.session_watches w
             SET status = 'expired',
                 pending_kinds = '{}',
                 pending_cursor = NULL,
                 expire_on_dispatch = false,
                 not_before = NULL,
                 updated_at = now()
             WHERE w.status IN ('active', 'paused')
               AND (
                   w.expires_at <= now()
                   OR NOT EXISTS (
                       SELECT 1 FROM public.sessions s
                       WHERE s.thread_key = w.thread_key
                         AND s.status <> 'archived'
                   )
               )",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Atomically drains due watches (either debounced `pending_kinds` or an explicitly
    /// configured overdue `fallback_at`) into single-flight `watch.watch_dispatches` rows
    /// in `prepared` phase.
    pub async fn prepare_due_dispatches(&self, limit: i64) -> Result<u64, WatchError> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            watch_columns!(),
            " FROM watch.session_watches w
             WHERE w.status = 'active'
               AND w.expires_at > now()
               AND (
                   (cardinality(w.pending_kinds) > 0 AND (w.not_before IS NULL OR w.not_before <= now()))
                   OR (w.fallback_at IS NOT NULL AND w.fallback_at <= now())
               )
               AND NOT EXISTS (
                   SELECT 1 FROM watch.watch_dispatches d
                   WHERE d.watch_id = w.id
                     AND d.phase IN ('prepared', 'submitted')
               )
             ORDER BY COALESCE(w.not_before, w.fallback_at) ASC
             LIMIT $1
             FOR UPDATE OF w SKIP LOCKED"
        ))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;

        let mut prepared = 0_u64;

        for row in &rows {
            let watch = watch_from_row(row)?;
            let kinds: Vec<String> = if watch.pending_kinds.is_empty() {
                vec![SignalKind::FALLBACK.as_str().to_owned()]
            } else {
                watch
                    .pending_kinds
                    .iter()
                    .map(|k| k.as_str().to_owned())
                    .collect()
            };
            let is_terminal = watch.expire_on_dispatch;
            let dispatch_id = new_dispatch_id();

            sqlx::query(
                "INSERT INTO watch.watch_dispatches (
                    id, watch_id, thread_key, principal, requester_id,
                    resource_key, role, kinds, terminal, since_cursor, target_cursor, phase, next_try_at
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'prepared', now())",
            )
            .bind(&dispatch_id)
            .bind(&watch.id)
            .bind(&watch.thread_key)
            .bind(&watch.principal)
            .bind(watch.requester_id.as_deref())
            .bind(&watch.resource_key)
            .bind(&watch.role)
            .bind(&kinds)
            .bind(is_terminal)
            .bind(watch.cursor.as_deref())
            .bind(watch.pending_cursor.as_deref())
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE watch.session_watches
                 SET pending_kinds = '{}',
                     pending_cursor = NULL,
                     expire_on_dispatch = false,
                     not_before = NULL,
                     fallback_at = CASE
                         WHEN fallback_seconds IS NOT NULL
                             THEN now() + make_interval(secs => fallback_seconds)
                         ELSE NULL
                     END,
                     updated_at = now()
                 WHERE id = $1",
            )
            .bind(&watch.id)
            .execute(&mut *tx)
            .await?;

            prepared += 1;
        }

        tx.commit().await?;
        Ok(prepared)
    }

    /// Claims up to `limit` due dispatches (`prepared` or `submitted`) with a fresh lease token.
    pub async fn claim_pending_dispatches(
        &self,
        limit: i64,
        lease_secs: i64,
    ) -> Result<Vec<WatchDispatch>, WatchError> {
        let lease_token = new_lease_token();
        let lease_interval = lease_secs.max(10) as f64;
        let rows = sqlx::query(
            "WITH claimed AS (
                SELECT id
                FROM watch.watch_dispatches
                WHERE phase IN ('prepared', 'submitted')
                  AND next_try_at <= now()
                  AND (lease_until IS NULL OR lease_until <= now())
                ORDER BY next_try_at ASC, created_at ASC
                LIMIT $1
                FOR UPDATE SKIP LOCKED
             )
             UPDATE watch.watch_dispatches d
             SET lease_token = $2,
                 lease_until = now() + make_interval(secs => $3),
                 updated_at = now()
             FROM claimed
             WHERE d.id = claimed.id
             RETURNING d.id, d.watch_id, d.thread_key, d.principal, d.requester_id,
                       d.resource_key, d.role, d.kinds, d.terminal, d.since_cursor, d.target_cursor,
                       d.prepared_input, d.execution_id, d.phase, d.attempts, d.next_try_at,
                       d.lease_token, d.lease_until, d.last_error, d.provider_message_id,
                       d.delivery_lease_until, d.delivered_at, d.created_at, d.updated_at",
        )
        .bind(limit)
        .bind(&lease_token)
        .bind(lease_interval)
        .fetch_all(&self.pool)
        .await?;

        rows.iter().map(dispatch_from_row).collect()
    }

    /// Persists the frozen `prepared_input` JSONB before submitting to the session runtime
    /// so retries across crashes or deploys always send an identical prompt digest.
    pub async fn freeze_prepared_input(
        &self,
        dispatch_id: &str,
        lease_token: &str,
        prepared_input: &serde_json::Value,
    ) -> Result<(), WatchError> {
        sqlx::query(
            "UPDATE watch.watch_dispatches
             SET prepared_input = $3,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2
               AND phase = 'prepared'",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .bind(prepared_input)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Transitions a `prepared` dispatch to `submitted` with the runtime `execution_id`.
    pub async fn mark_submitted(
        &self,
        dispatch_id: &str,
        lease_token: &str,
        execution_id: &str,
    ) -> Result<(), WatchError> {
        sqlx::query(
            "UPDATE watch.watch_dispatches
             SET phase = 'submitted',
                 execution_id = $3,
                 next_try_at = now() + interval '5 seconds',
                 lease_token = NULL,
                 lease_until = NULL,
                 last_error = NULL,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2
               AND phase = 'prepared'",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .bind(execution_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Defers a `prepared` dispatch when the target session is busy running another turn.
    /// Does not increment `attempts`.
    pub async fn defer_busy(
        &self,
        dispatch_id: &str,
        lease_token: &str,
        retry_secs: i64,
    ) -> Result<(), WatchError> {
        let interval = retry_secs.max(5) as f64;
        sqlx::query(
            "UPDATE watch.watch_dispatches
             SET next_try_at = now() + make_interval(secs => $3),
                 lease_token = NULL,
                 lease_until = NULL,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2
               AND phase = 'prepared'",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .bind(interval)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Releases the worker lease on a still-running `submitted` dispatch and schedules the next check.
    pub async fn recheck_submitted_later(
        &self,
        dispatch_id: &str,
        lease_token: &str,
        recheck_secs: i64,
    ) -> Result<(), WatchError> {
        let interval = recheck_secs.max(5) as f64;
        sqlx::query(
            "UPDATE watch.watch_dispatches
             SET next_try_at = now() + make_interval(secs => $3),
                 lease_token = NULL,
                 lease_until = NULL,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2
               AND phase = 'submitted'",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .bind(interval)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks a `submitted` dispatch completed (or `delivered` if a channel bot already delivered it).
    pub async fn mark_completed(
        &self,
        dispatch_id: &str,
        lease_token: &str,
    ) -> Result<(), WatchError> {
        let mut tx = self.pool.begin().await?;
        let completed: Option<(String, Option<String>, bool)> = sqlx::query_as(
            "UPDATE watch.watch_dispatches
             SET phase = CASE WHEN delivered_at IS NOT NULL THEN 'delivered' ELSE 'completed' END,
                 lease_token = NULL,
                 lease_until = NULL,
                 last_error = NULL,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2
               AND phase = 'submitted'
             RETURNING watch_id, target_cursor, terminal",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((watch_id, target_cursor, terminal)) = completed {
            sqlx::query(
                "UPDATE watch.session_watches
                 SET cursor = CASE
                         WHEN cursor IS NULL OR watch.cursor_order_key(resource_key, $2)
                             > watch.cursor_order_key(resource_key, cursor)
                             THEN COALESCE($2, cursor)
                         ELSE cursor
                     END,
                     status = CASE
                         WHEN $3 AND status IN ('active', 'paused') AND (
                             pending_cursor IS NULL
                             OR watch.cursor_order_key(resource_key, pending_cursor)
                                 <= watch.cursor_order_key(resource_key, $2)
                         ) THEN 'expired'
                         ELSE status
                     END,
                     updated_at = now()
                 WHERE id = $1",
            )
            .bind(watch_id)
            .bind(target_cursor.as_deref())
            .bind(terminal)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Records a failed execution or submission attempt. Retries `prepared` dispatches with
    /// exponential backoff up to `max_attempts`, pausing the watch once exhausted.
    #[allow(clippy::too_many_arguments)]
    pub async fn mark_failed_or_retry(
        &self,
        dispatch_id: &str,
        watch_id: &str,
        lease_token: &str,
        error: &str,
        current_attempts: i32,
        max_attempts: i32,
        is_terminal: bool,
    ) -> Result<(), WatchError> {
        let next_attempts = current_attempts.saturating_add(1);
        let exhausted = is_terminal || next_attempts >= max_attempts.max(1);

        let mut tx = self.pool.begin().await?;
        if exhausted {
            let result = sqlx::query(
                "UPDATE watch.watch_dispatches
                 SET phase = 'failed',
                     attempts = $3,
                     last_error = $4,
                     lease_token = NULL,
                     lease_until = NULL,
                     updated_at = now()
                 WHERE id = $1
                   AND lease_token = $2",
            )
            .bind(dispatch_id)
            .bind(lease_token)
            .bind(next_attempts)
            .bind(error)
            .execute(&mut *tx)
            .await?;

            if !is_terminal && result.rows_affected() > 0 {
                sqlx::query(
                    "UPDATE watch.session_watches
                     SET status = 'paused',
                         updated_at = now()
                     WHERE id = $1
                       AND status = 'active'",
                )
                .bind(watch_id)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let shift = (next_attempts.saturating_sub(1)).min(5) as u32;
            let backoff_secs = (30_i64.saturating_mul(1_i64 << shift)).min(600) as f64;
            sqlx::query(
                "UPDATE watch.watch_dispatches
                 SET attempts = $3,
                     last_error = $4,
                     next_try_at = now() + make_interval(secs => $5),
                     lease_token = NULL,
                     lease_until = NULL,
                     updated_at = now()
                 WHERE id = $1
                   AND lease_token = $2",
            )
            .bind(dispatch_id)
            .bind(lease_token)
            .bind(next_attempts)
            .bind(error)
            .bind(backoff_secs)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Permanently expires the watch and fails its current dispatch (e.g. archived session,
    /// principal mismatch, or deactivated requester).
    pub async fn expire_watch_and_fail_dispatch(
        &self,
        watch_id: &str,
        dispatch_id: &str,
        lease_token: &str,
        reason: &str,
    ) -> Result<(), WatchError> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            "UPDATE watch.watch_dispatches
             SET phase = 'failed',
                 last_error = $3,
                 lease_token = NULL,
                 lease_until = NULL,
                 updated_at = now()
             WHERE id = $1
               AND lease_token = $2",
        )
        .bind(dispatch_id)
        .bind(lease_token)
        .bind(reason)
        .execute(&mut *tx)
        .await?;

        if result.rows_affected() == 0 {
            return Ok(());
        }

        sqlx::query(
            "UPDATE watch.session_watches
             SET status = 'expired',
                 pending_kinds = '{}',
                 pending_cursor = NULL,
                 expire_on_dispatch = false,
                 not_before = NULL,
                 updated_at = now()
             WHERE id = $1
               AND status IN ('active', 'paused')",
        )
        .bind(watch_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }
}

fn new_watch_id() -> String {
    format!("wat_{}", Uuid::new_v4().simple())
}

fn new_dispatch_id() -> String {
    format!("wd_{}", Uuid::new_v4().simple())
}

fn new_lease_token() -> String {
    format!("wl_{}", Uuid::new_v4().simple())
}

fn watch_from_row(row: &PgRow) -> Result<SessionWatch, WatchError> {
    let status_raw: String = row.try_get("status")?;
    let pending_raw: Vec<String> = row.try_get("pending_kinds")?;
    let pending_kinds = pending_raw
        .iter()
        .map(|s| SignalKind::parse(s))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(SessionWatch {
        id: row.try_get("id")?,
        principal: row.try_get("principal")?,
        resource_key: row.try_get("resource_key")?,
        role: row.try_get("role")?,
        thread_key: row.try_get("thread_key")?,
        requester_id: row.try_get("requester_id")?,
        status: WatchStatus::from_str(&status_raw)?,
        head_sha: row.try_get("head_sha")?,
        cursor: row.try_get("cursor")?,
        pending_cursor: row.try_get("pending_cursor")?,
        pending_kinds,
        expire_on_dispatch: row.try_get("expire_on_dispatch")?,
        not_before: row.try_get("not_before")?,
        fallback_seconds: row
            .try_get::<Option<i32>, _>("fallback_seconds")?
            .map(i64::from),
        fallback_at: row.try_get("fallback_at")?,
        expires_at: row.try_get("expires_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn dispatch_from_row(row: &PgRow) -> Result<WatchDispatch, WatchError> {
    let phase_raw: String = row.try_get("phase")?;
    let kinds_raw: Vec<String> = row.try_get("kinds")?;
    let kinds = kinds_raw
        .iter()
        .map(|s| SignalKind::parse(s))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(WatchDispatch {
        id: row.try_get("id")?,
        watch_id: row.try_get("watch_id")?,
        thread_key: row.try_get("thread_key")?,
        principal: row.try_get("principal")?,
        requester_id: row.try_get("requester_id")?,
        resource_key: row.try_get("resource_key")?,
        role: row.try_get("role")?,
        kinds,
        terminal: row.try_get("terminal")?,
        since_cursor: row.try_get("since_cursor")?,
        target_cursor: row.try_get("target_cursor")?,
        prepared_input: row.try_get("prepared_input")?,
        execution_id: row.try_get("execution_id")?,
        phase: DispatchPhase::from_str(&phase_raw)?,
        attempts: row.try_get("attempts")?,
        next_try_at: row.try_get("next_try_at")?,
        lease_token: row.try_get("lease_token")?,
        lease_until: row.try_get("lease_until")?,
        last_error: row.try_get("last_error")?,
        provider_message_id: row.try_get("provider_message_id")?,
        delivery_lease_until: row.try_get("delivery_lease_until")?,
        delivered_at: row.try_get("delivered_at")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
