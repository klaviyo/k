//! Domain types, validation, authorization seam, and deterministic wake formatting
//! for `centaur-watch`.

use std::{collections::BTreeSet, fmt, str::FromStr};

use async_trait::async_trait;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

/// Default watch lifetime when the caller does not specify `ttl_seconds` (24 hours).
pub const DEFAULT_TTL_SECS: i64 = 24 * 60 * 60;
/// Minimum allowed watch TTL (1 minute).
pub const MIN_TTL_SECS: i64 = 60;
/// Maximum allowed watch TTL (7 days).
pub const MAX_TTL_SECS: i64 = 7 * 24 * 60 * 60;
/// Default fallback reconciliation interval (0 = disabled; event-only by default).
pub const DEFAULT_FALLBACK_SECS: i64 = 0;
/// Minimum allowed periodic fallback interval when explicitly enabled (1 minute).
pub const MIN_FALLBACK_SECS: i64 = 60;
/// Maximum allowed periodic fallback interval when explicitly enabled (24 hours).
pub const MAX_FALLBACK_SECS: i64 = 24 * 60 * 60;
/// Maximum allowed coalescing debounce window for an inbound signal (5 minutes).
pub const MAX_DEBOUNCE_SECS: i64 = 300;
/// Default worker lease duration while preparing/submitting a dispatch (60 seconds).
pub const DEFAULT_DISPATCH_LEASE_SECS: i64 = 60;
/// Default retry delay when the target session is already running another turn.
pub const DEFAULT_BUSY_DEFER_SECS: i64 = 15;
/// Maximum failed submission attempts before pausing the watch.
pub const DEFAULT_MAX_ATTEMPTS: i32 = 5;
/// Default watch role when the caller omits `role`.
pub const DEFAULT_ROLE: &str = "default";

#[derive(Debug, Error)]
pub enum WatchError {
    #[error("invalid resource_key: {0}")]
    InvalidResourceKey(String),
    #[error("invalid role: {0}")]
    InvalidRole(String),
    #[error("invalid head_sha: {0}")]
    InvalidHeadSha(String),
    #[error("invalid cursor: {0}")]
    InvalidCursor(String),
    #[error("invalid signal: {0}")]
    InvalidSignal(String),
    #[error("invalid ttl_seconds: {0}")]
    InvalidTtl(String),
    #[error("invalid fallback_seconds: {0}")]
    InvalidFallback(String),
    #[error("watch not found")]
    NotFound,
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("authorization check failed: {0}")]
    Authorization(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// GitHub pull-request signal kinds under the `github.*` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GithubSignalKind {
    PrSync,
    CiFailed,
    CiPassed,
    ReviewSubmitted,
    Comment,
    PrClosed,
}

impl GithubSignalKind {
    pub const ALL: [Self; 6] = [
        Self::PrSync,
        Self::CiFailed,
        Self::CiPassed,
        Self::ReviewSubmitted,
        Self::Comment,
        Self::PrClosed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrSync => "github.pr_sync",
            Self::CiFailed => "github.ci_failed",
            Self::CiPassed => "github.ci_passed",
            Self::ReviewSubmitted => "github.review_submitted",
            Self::Comment => "github.comment",
            Self::PrClosed => "github.pr_closed",
        }
    }

    pub const fn default_wake(self) -> bool {
        !matches!(self, Self::PrSync)
    }

    pub const fn default_terminal(self) -> bool {
        matches!(self, Self::PrClosed)
    }

    pub const fn default_debounce_secs(self) -> i64 {
        match self {
            Self::CiFailed | Self::CiPassed => 30,
            Self::ReviewSubmitted | Self::Comment => 5,
            Self::PrSync | Self::PrClosed => 0,
        }
    }
}

/// Linear issue signal kinds under the `linear.*` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinearSignalKind {
    Comment,
    StatusChanged,
    AssigneeChanged,
    IssueUpdated,
    IssueClosed,
}

impl LinearSignalKind {
    pub const ALL: [Self; 5] = [
        Self::Comment,
        Self::StatusChanged,
        Self::AssigneeChanged,
        Self::IssueUpdated,
        Self::IssueClosed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Comment => "linear.comment",
            Self::StatusChanged => "linear.status_changed",
            Self::AssigneeChanged => "linear.assignee_changed",
            Self::IssueUpdated => "linear.issue_updated",
            Self::IssueClosed => "linear.issue_closed",
        }
    }

    pub const fn default_wake(self) -> bool {
        true
    }

    pub const fn default_terminal(self) -> bool {
        matches!(self, Self::IssueClosed)
    }

    pub const fn default_debounce_secs(self) -> i64 {
        match self {
            Self::Comment | Self::StatusChanged | Self::AssigneeChanged => 5,
            Self::IssueUpdated => 10,
            Self::IssueClosed => 0,
        }
    }
}

/// Slack thread signal kinds under the `slack.*` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlackSignalKind {
    Message,
}

impl SlackSignalKind {
    pub const ALL: [Self; 1] = [Self::Message];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "slack.message",
        }
    }

    pub const fn default_wake(self) -> bool {
        true
    }

    pub const fn default_terminal(self) -> bool {
        false
    }

    pub const fn default_debounce_secs(self) -> i64 {
        match self {
            Self::Message => 5,
        }
    }
}

/// Engine-internal signal kinds under the `watch.*` namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WatchSystemSignalKind {
    Fallback,
}

impl WatchSystemSignalKind {
    pub const ALL: [Self; 1] = [Self::Fallback];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fallback => "watch.fallback",
        }
    }
}

/// Exhaustive, namespaced signal kind hierarchy shared across `crates/centaur-watch`
/// and `packages/watch-events` (`@centaur/watch-events`).
///
/// New signal sources add a namespaced sub-enum variant here and register the
/// same wire strings in `packages/watch-events/signal-kinds.json` (enforced by
/// cross-language parity tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SignalKind {
    Github(GithubSignalKind),
    Linear(LinearSignalKind),
    Slack(SlackSignalKind),
    Watch(WatchSystemSignalKind),
}

impl SignalKind {
    pub const FALLBACK: Self = Self::Watch(WatchSystemSignalKind::Fallback);

    pub const ALL: [Self; 13] = [
        Self::Github(GithubSignalKind::PrSync),
        Self::Github(GithubSignalKind::CiFailed),
        Self::Github(GithubSignalKind::CiPassed),
        Self::Github(GithubSignalKind::ReviewSubmitted),
        Self::Github(GithubSignalKind::Comment),
        Self::Github(GithubSignalKind::PrClosed),
        Self::Linear(LinearSignalKind::Comment),
        Self::Linear(LinearSignalKind::StatusChanged),
        Self::Linear(LinearSignalKind::AssigneeChanged),
        Self::Linear(LinearSignalKind::IssueUpdated),
        Self::Linear(LinearSignalKind::IssueClosed),
        Self::Slack(SlackSignalKind::Message),
        Self::Watch(WatchSystemSignalKind::Fallback),
    ];

    pub const fn namespace(self) -> &'static str {
        match self {
            Self::Github(_) => "github",
            Self::Linear(_) => "linear",
            Self::Slack(_) => "slack",
            Self::Watch(_) => "watch",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Github(kind) => kind.as_str(),
            Self::Linear(kind) => kind.as_str(),
            Self::Slack(kind) => kind.as_str(),
            Self::Watch(kind) => kind.as_str(),
        }
    }

    pub const fn default_wake(self) -> bool {
        match self {
            Self::Github(kind) => kind.default_wake(),
            Self::Linear(kind) => kind.default_wake(),
            Self::Slack(kind) => kind.default_wake(),
            Self::Watch(WatchSystemSignalKind::Fallback) => true,
        }
    }

    pub const fn default_terminal(self) -> bool {
        match self {
            Self::Github(kind) => kind.default_terminal(),
            Self::Linear(kind) => kind.default_terminal(),
            Self::Slack(kind) => kind.default_terminal(),
            Self::Watch(WatchSystemSignalKind::Fallback) => false,
        }
    }

    pub const fn default_debounce_secs(self) -> i64 {
        match self {
            Self::Github(kind) => kind.default_debounce_secs(),
            Self::Linear(kind) => kind.default_debounce_secs(),
            Self::Slack(kind) => kind.default_debounce_secs(),
            Self::Watch(WatchSystemSignalKind::Fallback) => 0,
        }
    }

    /// Parses a canonical namespaced `<source>.<event>` signal kind.
    pub fn parse(raw: &str) -> Result<Self, WatchError> {
        let trimmed = raw.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == trimmed)
            .ok_or_else(|| {
                WatchError::InvalidSignal(format!("unsupported signal kind '{trimmed}'"))
            })
    }
}

impl AsRef<str> for SignalKind {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SignalKind {
    type Err = WatchError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for SignalKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SignalKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchStatus {
    Active,
    Paused,
    Released,
    Expired,
}

impl WatchStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Released => "released",
            Self::Expired => "expired",
        }
    }
}

impl FromStr for WatchStatus {
    type Err = WatchError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "released" => Ok(Self::Released),
            "expired" => Ok(Self::Expired),
            other => Err(WatchError::InvalidSignal(format!(
                "unknown watch status '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchPhase {
    Prepared,
    Submitted,
    Completed,
    Failed,
    Delivered,
}

impl DispatchPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Submitted => "submitted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Delivered => "delivered",
        }
    }
}

impl FromStr for DispatchPhase {
    type Err = WatchError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "prepared" => Ok(Self::Prepared),
            "submitted" => Ok(Self::Submitted),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "delivered" => Ok(Self::Delivered),
            other => Err(WatchError::InvalidSignal(format!(
                "unknown dispatch phase '{other}'"
            ))),
        }
    }
}

/// Durable session subscription row in `watch.session_watches`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionWatch {
    pub id: String,
    pub principal: String,
    pub resource_key: String,
    pub role: String,
    pub thread_key: String,
    pub requester_id: Option<String>,
    pub status: WatchStatus,
    pub head_sha: Option<String>,
    pub cursor: Option<String>,
    pub pending_cursor: Option<String>,
    pub pending_kinds: Vec<SignalKind>,
    pub expire_on_dispatch: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub not_before: Option<OffsetDateTime>,
    pub fallback_seconds: Option<i64>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub fallback_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Durable single-flight dispatch and delivery handoff row in `watch.watch_dispatches`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchDispatch {
    pub id: String,
    pub watch_id: String,
    pub thread_key: String,
    pub principal: String,
    pub requester_id: Option<String>,
    pub resource_key: String,
    pub role: String,
    pub kinds: Vec<SignalKind>,
    pub terminal: bool,
    pub since_cursor: Option<String>,
    pub target_cursor: Option<String>,
    pub prepared_input: Option<serde_json::Value>,
    pub execution_id: Option<String>,
    pub phase: DispatchPhase,
    pub attempts: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub next_try_at: OffsetDateTime,
    pub lease_token: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub lease_until: Option<OffsetDateTime>,
    pub last_error: Option<String>,
    pub provider_message_id: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub delivery_lease_until: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub delivered_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Input for creating or upserting a watch for `(principal, resource_key, role)`.
#[derive(Debug, Clone)]
pub struct ClaimWatchInput {
    pub principal: String,
    pub resource_key: String,
    pub role: String,
    pub thread_key: String,
    pub requester_id: Option<String>,
    pub head_sha: Option<String>,
    pub cursor: Option<String>,
    pub ttl_seconds: Option<i64>,
    /// Optional periodic fallback interval in seconds (`None` or `Some(0)` disables fallback).
    pub fallback_seconds: Option<i64>,
}

/// Input for updating an existing watch owned by `principal`.
#[derive(Debug, Clone, Default)]
pub struct PatchWatchInput {
    pub head_sha: Option<String>,
    pub cursor: Option<String>,
    pub ttl_seconds: Option<i64>,
    /// Optional periodic fallback interval in seconds (`None` = unchanged, `Some(0)` = disable).
    pub fallback_seconds: Option<i64>,
    pub resume: bool,
}

/// Pointer-only inbound signal relayed by a trusted ingress bot (`githubbot`, `slackbotv2`, `linearbot`).
#[derive(Debug, Clone, Deserialize)]
pub struct InboundSignal {
    /// Namespaced signal kind token (e.g. `github.ci_failed`, `slack.message`, `linear.comment`).
    pub kind: SignalKind,
    /// Additional changes from the same event, applied atomically.
    #[serde(default)]
    pub kinds: Vec<SignalKind>,
    /// Session thread that already received this event directly.
    #[serde(default)]
    pub origin_thread_key: Option<String>,
    /// Canonical resource key when known (e.g. `github:pr:org/repo#42`, `slack:thread:C123:1700000000.123456`, `linear:issue:550e8400-e29b-41d4-a716-446655440000`).
    #[serde(default)]
    pub resource_key: Option<String>,
    /// Repository slug (`owner/repo`) used alongside `head_sha` when a webhook
    /// (such as GitHub `status`) does not include PR numbers.
    #[serde(default)]
    pub repo: Option<String>,
    /// Commit SHA associated with the event (silent sync updates this; `status` matches by it).
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Monotonic event cursor/timestamp (e.g. Slack `ts` or Linear RFC3339 timestamp)
    /// used to suppress replays and advance the watch watermark after successful dispatch.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Optional override for whether this signal schedules a wake turn;
    /// defaults to true if any kind wakes by default.
    #[serde(default)]
    pub wake: Option<bool>,
    /// Marks a terminal resource state when true or when any kind is terminal.
    #[serde(default)]
    pub terminal: Option<bool>,
    /// Optional override for coalescing debounce window in seconds (`0..=300`);
    /// defaults to the shortest debounce across the kinds.
    #[serde(default)]
    pub debounce_seconds: Option<i64>,
}

impl InboundSignal {
    fn all_kinds(&self) -> impl Iterator<Item = SignalKind> + '_ {
        std::iter::once(self.kind).chain(self.kinds.iter().copied())
    }

    pub fn effective_kinds(&self) -> Vec<SignalKind> {
        self.all_kinds()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn effective_wake(&self) -> bool {
        self.wake
            .unwrap_or_else(|| self.all_kinds().any(SignalKind::default_wake))
    }

    pub fn effective_terminal(&self) -> bool {
        self.terminal == Some(true) || self.all_kinds().any(SignalKind::default_terminal)
    }

    pub fn effective_debounce_secs(&self) -> i64 {
        self.debounce_seconds
            .unwrap_or_else(|| {
                self.all_kinds()
                    .map(SignalKind::default_debounce_secs)
                    .min()
                    .unwrap_or(0)
            })
            .clamp(0, MAX_DEBOUNCE_SECS)
    }
}

/// Result of applying an inbound signal against active watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SignalApplyResult {
    pub matched_watches: u64,
}

/// Pluggable authorization seam checked before claiming or submitting a watch.
///
/// The default `AllowAllAuthorizer` keeps `centaur-api-server` free of provider
/// read credentials while allowing live provider read-permission checks to be
/// plugged in later without schema or API changes.
#[async_trait]
pub trait ResourceAuthorizer: Send + Sync {
    async fn authorize_claim(
        &self,
        principal: &str,
        resource_key: &str,
        thread_key: &str,
    ) -> Result<(), WatchError>;
}

/// Default no-op authorizer that relies on principal-scoped watch isolation,
/// verified session ownership, closed signal enums, and ingress repo filters.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllAuthorizer;

#[async_trait]
impl ResourceAuthorizer for AllowAllAuthorizer {
    async fn authorize_claim(
        &self,
        _principal: &str,
        _resource_key: &str,
        _thread_key: &str,
    ) -> Result<(), WatchError> {
        Ok(())
    }
}

/// Validates and canonicalizes a resource key (e.g. `github:pr:org/repo#42`,
/// `slack:thread:C123:1700000000.123456`, `linear:issue:550e8400-e29b-41d4-a716-446655440000`).
pub fn normalize_resource_key(raw: &str) -> Result<String, WatchError> {
    let trimmed = raw.trim();
    if trimmed.len() < 3 || trimmed.len() > 256 {
        return Err(WatchError::InvalidResourceKey(
            "must be between 3 and 256 characters".into(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(WatchError::InvalidResourceKey(
            "must not contain whitespace or control characters".into(),
        ));
    }

    let lowered = trimmed.to_ascii_lowercase();
    let mut parts = lowered.splitn(3, ':');
    let (Some(provider), Some(kind), Some(identifier)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(WatchError::InvalidResourceKey(
            "expected '<provider>:<kind>:<identifier>'".into(),
        ));
    };

    if !is_slug(provider) || !is_slug(kind) || identifier.is_empty() {
        return Err(WatchError::InvalidResourceKey(
            "provider and kind must be [a-z0-9_-]+ and identifier must be non-empty".into(),
        ));
    }

    if provider == "github" && kind == "pr" {
        let Some((repo, pr_num)) = identifier.rsplit_once('#') else {
            return Err(WatchError::InvalidResourceKey(
                "github:pr key must match 'github:pr:<owner>/<repo>#<number>'".into(),
            ));
        };
        normalize_repo(repo).map_err(|err| WatchError::InvalidResourceKey(err.to_string()))?;
        let number = positive_integer(pr_num).ok_or_else(|| {
            WatchError::InvalidResourceKey("pull request number must be a positive integer".into())
        })?;
        return Ok(format!("github:pr:{repo}#{number}"));
    }

    if provider == "slack" && kind == "thread" {
        let Some((channel_id, thread_ts)) = identifier.split_once(':') else {
            return Err(WatchError::InvalidResourceKey(
                "slack:thread key must match 'slack:thread:<channel_id>:<thread_ts>'".into(),
            ));
        };
        if !is_slack_channel_id(channel_id) {
            return Err(WatchError::InvalidResourceKey(
                "slack channel_id must start with C, G, or D followed by alphanumerics".into(),
            ));
        }
        let thread_ts = normalize_slack_ts(thread_ts).ok_or_else(|| {
            WatchError::InvalidResourceKey("slack thread_ts must match '<digits>.<digits>'".into())
        })?;
        // Slack Web API channel IDs are uppercase (`C...`, `G...`, `D...`).
        return Ok(format!(
            "slack:thread:{}:{thread_ts}",
            channel_id.to_ascii_uppercase()
        ));
    }

    if provider == "linear" && kind == "issue" {
        if identifier.len() != 36 {
            return Err(WatchError::InvalidResourceKey(
                "linear:issue key must match 'linear:issue:<uuid>' (use issue.id from connectors/linear)".into(),
            ));
        }
        let parsed = Uuid::parse_str(identifier).map_err(|_| {
            WatchError::InvalidResourceKey(
                "linear:issue key must match 'linear:issue:<uuid>' (use issue.id from connectors/linear)".into(),
            )
        })?;
        return Ok(format!("linear:issue:{}", parsed.hyphenated()));
    }

    Ok(lowered)
}

/// Validates and canonicalizes a watch role (e.g. `pr-shepherd`, `reviewer`).
pub fn normalize_role(raw: &str) -> Result<String, WatchError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(WatchError::InvalidRole(
            "must be between 1 and 64 characters".into(),
        ));
    }
    if !is_slug(&trimmed) {
        return Err(WatchError::InvalidRole(
            "must contain only lowercase letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(trimmed)
}

/// Validates and canonicalizes a repository slug (`owner/repo`).
pub fn normalize_repo(raw: &str) -> Result<String, WatchError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let mut parts = trimmed.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(WatchError::InvalidSignal(
            "repo must match '<owner>/<repo>'".into(),
        ));
    };
    if owner.is_empty() || repo.is_empty() || !is_repo_segment(owner) || !is_repo_segment(repo) {
        return Err(WatchError::InvalidSignal(
            "repo contains invalid owner or repository characters".into(),
        ));
    }
    Ok(trimmed)
}

/// Validates and canonicalizes a commit SHA (7..=64 hex characters).
pub fn normalize_head_sha(raw: &str) -> Result<String, WatchError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() < 7 || trimmed.len() > 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WatchError::InvalidHeadSha(
            "must be 7 to 64 hexadecimal characters".into(),
        ));
    }
    Ok(trimmed)
}

/// Validates an opaque event cursor and normalizes RFC3339 timestamps to UTC microseconds.
pub fn normalize_cursor(raw: &str) -> Result<String, WatchError> {
    validate_cursor_chars(raw)?;
    match OffsetDateTime::parse(raw, &Rfc3339) {
        Ok(dt) => format_rfc3339_cursor(dt),
        Err(_) => Ok(raw.to_owned()),
    }
}

/// Validates a cursor against the resource provider's event format.
pub fn normalize_cursor_for_resource(resource_key: &str, raw: &str) -> Result<String, WatchError> {
    validate_cursor_chars(raw)?;
    if resource_key.starts_with("slack:thread:") {
        return normalize_slack_ts(raw)
            .ok_or_else(|| WatchError::InvalidCursor("expected a Slack timestamp".into()));
    }
    if resource_key.starts_with("linear:issue:") {
        let dt = OffsetDateTime::parse(raw, &Rfc3339)
            .map_err(|_| WatchError::InvalidCursor("expected an RFC3339 timestamp".into()))?;
        return format_rfc3339_cursor(dt);
    }
    normalize_cursor(raw)
}

fn validate_cursor_chars(raw: &str) -> Result<(), WatchError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(WatchError::InvalidCursor(
            "must be between 1 and 128 characters".into(),
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._:+-".contains(&b))
    {
        return Err(WatchError::InvalidCursor(
            "must contain only ASCII letters, digits, or ._:+-".into(),
        ));
    }
    Ok(())
}

fn format_rfc3339_cursor(dt: OffsetDateTime) -> Result<String, WatchError> {
    let utc = dt
        .checked_to_offset(UtcOffset::UTC)
        .filter(|utc| (0..=9999).contains(&utc.year()))
        .ok_or_else(|| {
            WatchError::InvalidCursor("UTC year must be between 0000 and 9999".into())
        })?;
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        utc.year(),
        utc.month() as u8,
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.microsecond(),
    ))
}

/// Validates watch TTL seconds against configured bounds.
pub fn validate_ttl_seconds(ttl_seconds: Option<i64>) -> Result<i64, WatchError> {
    let ttl = ttl_seconds.unwrap_or(DEFAULT_TTL_SECS);
    if !(MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl) {
        return Err(WatchError::InvalidTtl(format!(
            "must be between {MIN_TTL_SECS} and {MAX_TTL_SECS} seconds"
        )));
    }
    Ok(ttl)
}

/// Validates optional periodic fallback interval in seconds.
///
/// `None` and `Some(0)` disable periodic fallback checks (event-only watch).
/// Positive values must fall within `MIN_FALLBACK_SECS..=MAX_FALLBACK_SECS`.
pub fn validate_fallback_seconds(fallback_seconds: Option<i64>) -> Result<Option<i64>, WatchError> {
    match fallback_seconds.unwrap_or(DEFAULT_FALLBACK_SECS) {
        0 => Ok(None),
        secs if (MIN_FALLBACK_SECS..=MAX_FALLBACK_SECS).contains(&secs) => Ok(Some(secs)),
        _ => Err(WatchError::InvalidFallback(format!(
            "must be 0 (disabled) or between {MIN_FALLBACK_SECS} and {MAX_FALLBACK_SECS} seconds"
        ))),
    }
}

/// Deterministic prompt delivered to the woken session.
///
/// Contains only canonical resource key, role, typed `<source>.<event>`
/// `SignalKind` tokens, and optional monotonic `since_cursor` — never untrusted
/// webhook payloads, comment text, or logs.
pub fn format_wake_prompt(
    resource_key: &str,
    role: &str,
    kinds: &[SignalKind],
    terminal: bool,
    since_cursor: Option<&str>,
) -> String {
    let kinds_csv = format_kinds_csv(kinds);
    let since_cursor =
        since_cursor.and_then(|cursor| normalize_cursor_for_resource(resource_key, cursor).ok());
    let since_cursor = since_cursor.as_deref();
    let cursor_suffix = match since_cursor {
        Some(cursor) if !cursor.is_empty() => format!(" (since cursor: {cursor})"),
        _ => String::new(),
    };

    if resource_key.starts_with("slack:thread:") {
        let inspect_note = match since_cursor {
            Some(cursor) if !cursor.is_empty() => format!(
                "Inspect new replies in {resource_key} using `slack.thread_replies` with `oldest: \"{cursor}\"` and `inclusive: false`. Slack includes the thread parent (`ts === thread_ts`) as `messages[0]` even with these filters. Count only replies with `ts > {cursor}` as new messages."
            ),
            _ => format!(
                "Inspect the current replies in {resource_key} using `slack.thread_replies` to see the messages and who sent them."
            ),
        };
        let lifecycle_note = if terminal {
            " The resource reached a terminal state. The watch expires when this wake completes unless there is a newer change."
        } else {
            " If no further follow-up is needed, release this watch."
        };
        return format!(
            "[centaur-watch] Signal received for {resource_key} (role: {role}){cursor_suffix}: {kinds_csv}.\n\
             {inspect_note} Then take the appropriate next step or update the user concisely.{lifecycle_note}"
        );
    }

    if resource_key.starts_with("linear:issue:") {
        let inspect_note = match since_cursor {
            Some(cursor) if !cursor.is_empty() => format!(
                "Inspect the current live state and comments of {resource_key} directly with your Linear tools (focusing on changes after {cursor}), then take the appropriate next step or update the user concisely."
            ),
            _ => format!(
                "Inspect the current live state and comments of {resource_key} directly with your Linear tools (do not rely on cached state), then take the appropriate next step or update the user concisely."
            ),
        };
        let lifecycle_note = if terminal {
            " The resource reached a terminal state. The watch expires when this wake completes unless there is a newer change."
        } else {
            " If no further follow-up is needed, release this watch."
        };
        return format!(
            "[centaur-watch] Signal received for {resource_key} (role: {role}){cursor_suffix}: {kinds_csv}.\n\
             {inspect_note}{lifecycle_note}"
        );
    }

    let lifecycle_note = if terminal {
        " The resource reached a terminal state. The watch expires when this wake completes unless there is a newer change."
    } else {
        " If no further follow-up is needed, release this watch; if you push a new commit, update the watch head_sha."
    };

    format!(
        "[centaur-watch] Signal received for {resource_key} (role: {role}){cursor_suffix}: {kinds_csv}.\n\
         Inspect the current live state of {resource_key} directly with your tools (do not rely on cached state), \
         take the appropriate next step or update the user concisely.{lifecycle_note}"
    )
}

/// Compact summary recorded in `session_messages.metadata` for transcripts and UI.
pub fn format_wake_summary(resource_key: &str, role: &str, kinds: &[SignalKind]) -> String {
    let kinds_csv = format_kinds_csv(kinds);
    format!("Watch wake for {resource_key} ({role}): {kinds_csv}")
}

fn format_kinds_csv(kinds: &[SignalKind]) -> String {
    let ordered: BTreeSet<&str> = kinds.iter().map(|k| k.as_str()).collect();
    if ordered.is_empty() {
        SignalKind::FALLBACK.as_str().to_owned()
    } else {
        ordered.into_iter().collect::<Vec<_>>().join(", ")
    }
}

fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_repo_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
        })
}

fn is_slack_channel_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && matches!(bytes[0], b'c' | b'g' | b'd')
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn normalize_slack_ts(value: &str) -> Option<String> {
    let (secs, frac) = value.split_once('.')?;
    if !(1..=12).contains(&secs.len())
        || !(1..=6).contains(&frac.len())
        || !secs.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let secs = secs.parse::<u64>().ok()?;
    Some(format!("{secs}.{frac:0<6}"))
}

fn positive_integer(value: &str) -> Option<u64> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|&number| number > 0)
}
