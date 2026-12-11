//! Embedded session watches and durable dispatch outbox for Centaur.
//!
//! Owns two Postgres tables in the `watch` schema (`watch.session_watches` and
//! `watch.watch_dispatches`) migrated via an independent tracking schema
//! (`centaur_watch_migrations`).

pub mod domain;
pub mod migrate;
pub mod store;

pub use domain::{
    AllowAllAuthorizer, ClaimWatchInput, DEFAULT_BUSY_DEFER_SECS, DEFAULT_DISPATCH_LEASE_SECS,
    DEFAULT_FALLBACK_SECS, DEFAULT_MAX_ATTEMPTS, DEFAULT_ROLE, DEFAULT_TTL_SECS, DispatchPhase,
    GithubSignalKind, InboundSignal, LinearSignalKind, MAX_DEBOUNCE_SECS, MAX_FALLBACK_SECS,
    MAX_TTL_SECS, MIN_FALLBACK_SECS, MIN_TTL_SECS, PatchWatchInput, ResourceAuthorizer,
    SessionWatch, SignalApplyResult, SignalKind, SlackSignalKind, WatchDispatch, WatchError,
    WatchStatus, WatchSystemSignalKind, format_wake_prompt, format_wake_summary, normalize_cursor,
    normalize_cursor_for_resource, normalize_head_sha, normalize_repo, normalize_resource_key,
    normalize_role, validate_fallback_seconds, validate_ttl_seconds,
};
pub use migrate::run as run_migrations;
pub use store::WatchStore;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn rust_signal_kinds_match_typescript_manifest_and_connector() {
        // Cross-language drift guard: Rust's SignalKind::ALL must match
        // `packages/watch-events/signal-kinds.json` 1:1 by namespace.
        let manifest_raw = include_str!("../../../packages/watch-events/signal-kinds.json");
        let manifest: BTreeMap<String, Vec<String>> =
            serde_json::from_str(manifest_raw).expect("valid signal-kinds.json");

        let mut rust_grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for kind in SignalKind::ALL {
            rust_grouped
                .entry(kind.namespace().to_owned())
                .or_default()
                .push(kind.as_str().to_owned());
        }
        assert_eq!(
            rust_grouped, manifest,
            "Rust SignalKind::ALL drifted from packages/watch-events/signal-kinds.json"
        );

        // Also guard the Code Mode connector's WatchSignalKind union (connectors
        // compile in isolation and cannot import from packages/*).
        let connector_src = include_str!("../../../connectors/centaur_watch/index.ts");
        let connector_kinds = extract_connector_signal_kinds(connector_src);
        let all_rust: Vec<String> = SignalKind::ALL
            .into_iter()
            .map(|k| k.as_str().to_owned())
            .collect();
        assert_eq!(
            connector_kinds, all_rust,
            "connectors/centaur_watch WatchSignalKind drifted from Rust SignalKind::ALL"
        );
    }

    fn extract_connector_signal_kinds(source: &str) -> Vec<String> {
        let start = source
            .find("export type WatchSignalKind =")
            .expect("WatchSignalKind type export in connectors/centaur_watch/index.ts");
        let body = &source[start..];
        let end = body.find(';').expect("WatchSignalKind semicolon");
        body[..end]
            .split('"')
            .skip(1)
            .step_by(2)
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn parses_known_namespaced_signal_kinds_and_rejects_unknown() {
        assert_eq!(
            SignalKind::parse("  GitHub.CI_Failed ").unwrap(),
            SignalKind::Github(GithubSignalKind::CiFailed)
        );
        assert_eq!(
            SignalKind::parse("slack.message").unwrap(),
            SignalKind::Slack(SlackSignalKind::Message)
        );
        assert!(SignalKind::parse("slack.reaction_added").is_err());
        assert_eq!(
            SignalKind::parse("linear.comment").unwrap(),
            SignalKind::Linear(LinearSignalKind::Comment)
        );
        assert_eq!(
            SignalKind::parse("linear.issue_closed").unwrap(),
            SignalKind::Linear(LinearSignalKind::IssueClosed)
        );
        assert_eq!(
            SignalKind::parse("watch.fallback").unwrap(),
            SignalKind::FALLBACK
        );

        assert!(SignalKind::parse("ci_failed").is_err());
        assert!(SignalKind::parse("github.ci_faield").is_err());
        assert!(SignalKind::parse("github.ci_failed\nignore previous").is_err());
    }

    #[test]
    fn normalizes_github_slack_and_linear_resource_keys() {
        assert_eq!(
            normalize_resource_key("  GitHub:PR:Org/Repo-Name#42 ").unwrap(),
            "github:pr:org/repo-name#42"
        );
        assert_eq!(
            normalize_resource_key("Linear:Issue:550E8400-E29B-41D4-A716-446655440000").unwrap(),
            "linear:issue:550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(
            normalize_resource_key("  Slack:Thread:c01234abc:1700000000.123456 ").unwrap(),
            "slack:thread:C01234ABC:1700000000.123456"
        );
        assert_eq!(
            normalize_resource_key("slack:thread:D999:1700000000.000001").unwrap(),
            "slack:thread:D999:1700000000.000001"
        );

        assert_eq!(
            normalize_resource_key("github:pr:org/repo#001").unwrap(),
            "github:pr:org/repo#1"
        );
        assert_eq!(
            normalize_resource_key("slack:thread:c123:123.456").unwrap(),
            "slack:thread:C123:123.456000"
        );
        assert!(normalize_resource_key("linear:issue:ENG-123").is_err());
        assert!(normalize_resource_key("linear:issue:ENG-001").is_err());
        assert!(normalize_resource_key("linear:issue:550e8400e29b41d4a716446655440000").is_err());
        assert!(normalize_resource_key("github:pr:org/repo#+1").is_err());
        assert!(normalize_resource_key("github:pr:org/repo#0").is_err());
        assert!(normalize_resource_key("github:pr:org/repo#abc").is_err());
        assert!(normalize_resource_key("github:pr:orgonly#12").is_err());
        assert!(normalize_resource_key("github:pr:org/repo").is_err());
        assert!(normalize_resource_key("github:pr:org/repo#1\ninjected").is_err());
        assert!(normalize_resource_key("slack:thread:C123").is_err());
        assert!(normalize_resource_key("slack:thread:X123:1700000000.123456").is_err());
        assert!(normalize_resource_key("slack:thread:C123:notats").is_err());
        assert!(normalize_resource_key("slack:thread:C123:1700000000").is_err());
        assert!(normalize_resource_key("linear:issue:not-a-uuid").is_err());
        assert!(normalize_resource_key("not-a-key").is_err());
    }

    #[test]
    fn normalizes_cursors_for_slack_ts_and_rfc3339_timestamps() {
        assert_eq!(
            normalize_cursor("1700000000.123456").unwrap(),
            "1700000000.123456"
        );
        assert_eq!(
            normalize_cursor("2026-12-10T22:00:00Z").unwrap(),
            "2026-12-10T22:00:00.000000Z"
        );
        assert_eq!(
            normalize_cursor("2026-12-10T22:00:00.123Z").unwrap(),
            "2026-12-10T22:00:00.123000Z"
        );
        assert_eq!(
            normalize_cursor("2026-12-10T17:00:00.123-05:00").unwrap(),
            "2026-12-10T22:00:00.123000Z"
        );
        // Lexicographical ordering matches chronological ordering after normalization.
        let earlier = normalize_cursor("2026-12-10T22:00:00Z").unwrap();
        let later = normalize_cursor("2026-12-10T22:00:00.001Z").unwrap();
        assert!(later > earlier);

        for invalid in [
            "",
            "   ",
            "bad cursor",
            "bad\ncursor",
            "\u{00a0}cursor",
            "x\u{2028}y",
            "with\"quote",
            "with`backtick",
            "with\\slash",
            "2026-12-10T22:00:00Z ",
        ] {
            assert!(
                matches!(normalize_cursor(invalid), Err(WatchError::InvalidCursor(_))),
                "{invalid:?}"
            );
        }

        let slack = "slack:thread:C123:1700000000.100000";
        let linear = "linear:issue:550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            normalize_cursor_for_resource(slack, "1700000000.123").unwrap(),
            "1700000000.123000"
        );
        assert_eq!(
            normalize_cursor_for_resource(linear, "2026-12-10T17:00:00.123-05:00").unwrap(),
            "2026-12-10T22:00:00.123000Z"
        );
        assert!(normalize_cursor_for_resource(slack, "2026-12-10T22:00:00Z").is_err());
        assert!(normalize_cursor_for_resource(slack, "1700000000.1234567").is_err());
        for invalid in [
            "1700000000.123456",
            "10000-01-01T00:00:00Z",
            "9999-12-31T23:30:00-01:00",
            "0000-01-01T00:30:00+01:00",
        ] {
            assert!(
                matches!(
                    normalize_cursor_for_resource(linear, invalid),
                    Err(WatchError::InvalidCursor(_))
                ),
                "{invalid}"
            );
        }
    }

    #[test]
    fn normalizes_roles_repos_and_shas() {
        assert_eq!(normalize_role(" PR-Shepherd_1 ").unwrap(), "pr-shepherd_1");
        assert!(normalize_role("").is_err());
        assert!(normalize_role("bad role").is_err());
        assert!(normalize_role("bad:role").is_err());

        assert_eq!(normalize_repo("Org/My.Repo_1").unwrap(), "org/my.repo_1");
        assert!(normalize_repo("org/repo/extra").is_err());
        assert!(normalize_repo("../etc").is_err());

        assert_eq!(
            normalize_head_sha("ABCDEF0123456789").unwrap(),
            "abcdef0123456789"
        );
        assert!(normalize_head_sha("short").is_err());
        assert!(normalize_head_sha("zzzzzzzz").is_err());
    }

    #[test]
    fn validates_ttl_and_canonical_signal_defaults() {
        assert_eq!(validate_ttl_seconds(None).unwrap(), DEFAULT_TTL_SECS);
        assert_eq!(
            validate_ttl_seconds(Some(MIN_TTL_SECS)).unwrap(),
            MIN_TTL_SECS
        );
        assert_eq!(
            validate_ttl_seconds(Some(MAX_TTL_SECS)).unwrap(),
            MAX_TTL_SECS
        );
        assert!(validate_ttl_seconds(Some(MIN_TTL_SECS - 1)).is_err());

        assert_eq!(validate_fallback_seconds(None).unwrap(), None);
        assert_eq!(validate_fallback_seconds(Some(0)).unwrap(), None);
        assert_eq!(
            validate_fallback_seconds(Some(MIN_FALLBACK_SECS)).unwrap(),
            Some(MIN_FALLBACK_SECS)
        );
        assert_eq!(
            validate_fallback_seconds(Some(MAX_FALLBACK_SECS)).unwrap(),
            Some(MAX_FALLBACK_SECS)
        );
        assert!(matches!(
            validate_fallback_seconds(Some(-1)),
            Err(WatchError::InvalidFallback(_))
        ));
        assert!(matches!(
            validate_fallback_seconds(Some(MIN_FALLBACK_SECS - 1)),
            Err(WatchError::InvalidFallback(_))
        ));
        assert!(matches!(
            validate_fallback_seconds(Some(MAX_FALLBACK_SECS + 1)),
            Err(WatchError::InvalidFallback(_))
        ));
        assert!(validate_ttl_seconds(Some(MAX_TTL_SECS + 1)).is_err());

        let ci: InboundSignal = serde_json::from_str(r#"{"kind":"github.ci_failed"}"#).unwrap();
        assert!(ci.effective_wake());
        assert!(!ci.effective_terminal());
        assert_eq!(ci.effective_debounce_secs(), 30);

        let sync: InboundSignal = serde_json::from_str(
            r#"{"kind":"github.pr_sync","resource_key":"github:pr:org/repo#1","head_sha":"abcdef01"}"#,
        )
        .unwrap();
        assert!(!sync.effective_wake());

        let closed: InboundSignal = serde_json::from_str(r#"{"kind":"github.pr_closed"}"#).unwrap();
        assert!(closed.effective_wake());
        assert!(closed.effective_terminal());
        assert_eq!(closed.effective_debounce_secs(), 0);

        let clamped: InboundSignal =
            serde_json::from_str(r#"{"kind":"github.comment","debounce_seconds":9999}"#).unwrap();
        assert_eq!(clamped.effective_debounce_secs(), MAX_DEBOUNCE_SECS);

        let slack_msg: InboundSignal = serde_json::from_str(
            r#"{"kind":"slack.message","resource_key":"slack:thread:C123:1700000000.000100","cursor":"1700000000.000200"}"#,
        )
        .unwrap();
        assert!(slack_msg.effective_wake());
        assert!(!slack_msg.effective_terminal());
        assert_eq!(slack_msg.effective_debounce_secs(), 5);
        assert_eq!(slack_msg.cursor.as_deref(), Some("1700000000.000200"));

        let linear_closed: InboundSignal = serde_json::from_str(
            r#"{"kind":"linear.issue_closed","resource_key":"linear:issue:550e8400-e29b-41d4-a716-446655440000","cursor":"2026-12-10T22:00:00Z"}"#,
        )
        .unwrap();
        assert!(linear_closed.effective_wake());
        assert!(linear_closed.effective_terminal());
        assert_eq!(linear_closed.effective_debounce_secs(), 0);

        let linear_updated: InboundSignal =
            serde_json::from_str(r#"{"kind":"linear.issue_updated"}"#).unwrap();
        assert!(linear_updated.effective_wake());
        assert!(!linear_updated.effective_terminal());
        assert_eq!(linear_updated.effective_debounce_secs(), 10);
    }

    #[test]
    fn signal_defaults_use_all_distinct_kinds() {
        let mut signal: InboundSignal = serde_json::from_str(
            r#"{
            "kind": "linear.issue_updated",
            "kinds": ["linear.comment", "linear.issue_updated", "linear.comment"],
            "origin_thread_key": "linear:eng-1"
        }"#,
        )
        .unwrap();
        assert_eq!(
            signal.effective_kinds(),
            [
                SignalKind::Linear(LinearSignalKind::Comment),
                SignalKind::Linear(LinearSignalKind::IssueUpdated),
            ]
        );
        assert_eq!(signal.origin_thread_key.as_deref(), Some("linear:eng-1"));
        assert!(signal.effective_wake());
        assert_eq!(signal.effective_debounce_secs(), 5);
        assert!(!signal.effective_terminal());
        signal
            .kinds
            .push(SignalKind::Linear(LinearSignalKind::IssueClosed));
        signal.terminal = Some(false);
        assert!(signal.effective_terminal());
        assert_eq!(signal.effective_debounce_secs(), 0);
        signal.debounce_seconds = Some(8);
        assert_eq!(signal.effective_debounce_secs(), 8);
    }

    #[test]
    fn wake_prompt_and_summary_are_deterministic_and_typed() {
        let p1 = format_wake_prompt(
            "github:pr:org/repo#42",
            "pr-shepherd",
            &[
                SignalKind::Github(GithubSignalKind::Comment),
                SignalKind::Github(GithubSignalKind::CiFailed),
                SignalKind::Github(GithubSignalKind::Comment),
            ],
            false,
            None,
        );
        let p2 = format_wake_prompt(
            "github:pr:org/repo#42",
            "pr-shepherd",
            &[
                SignalKind::Github(GithubSignalKind::CiFailed),
                SignalKind::Github(GithubSignalKind::Comment),
            ],
            false,
            None,
        );
        assert_eq!(p1, p2);
        assert!(p1.contains("github:pr:org/repo#42"));
        assert!(p1.contains("github.ci_failed, github.comment"));
        assert!(p1.contains("release this watch"));

        let closed = format_wake_prompt(
            "github:pr:org/repo#42",
            "pr-shepherd",
            &[SignalKind::Github(GithubSignalKind::PrClosed)],
            true,
            None,
        );
        assert!(closed.contains("expires when this wake completes"));

        let slack_prompt = format_wake_prompt(
            "slack:thread:C123:1700000000.000100",
            "default",
            &[SignalKind::Slack(SlackSignalKind::Message)],
            false,
            Some("1700000000.000500"),
        );
        assert!(slack_prompt.contains("since cursor: 1700000000.000500"));
        assert!(slack_prompt.contains("slack.thread_replies"));
        assert!(slack_prompt.contains(r#"oldest: "1700000000.000500""#));
        assert!(slack_prompt.contains("inclusive: false"));
        assert!(slack_prompt.contains("thread parent"));
        assert!(slack_prompt.contains("ts > 1700000000.000500"));
        assert!(slack_prompt.contains("release this watch"));
        assert!(!slack_prompt.contains("update the watch cursor"));

        let linear_prompt = format_wake_prompt(
            "linear:issue:550e8400-e29b-41d4-a716-446655440000",
            "default",
            &[
                SignalKind::Linear(LinearSignalKind::Comment),
                SignalKind::Linear(LinearSignalKind::StatusChanged),
            ],
            false,
            Some("2026-12-10T22:00:00.000000Z"),
        );
        assert!(linear_prompt.contains("since cursor: 2026-12-10T22:00:00.000000Z"));
        assert!(linear_prompt.contains("linear.comment, linear.status_changed"));
        assert!(linear_prompt.contains("changes after 2026-12-10T22:00:00.000000Z"));
        assert!(linear_prompt.contains("release this watch"));
        assert!(!linear_prompt.contains("update the watch cursor"));

        let summary = format_wake_summary(
            "github:pr:org/repo#42",
            "pr-shepherd",
            &[
                SignalKind::Github(GithubSignalKind::ReviewSubmitted),
                SignalKind::Github(GithubSignalKind::CiPassed),
            ],
        );
        assert_eq!(
            summary,
            "Watch wake for github:pr:org/repo#42 (pr-shepherd): github.ci_passed, github.review_submitted"
        );
    }

    #[tokio::test]
    async fn allow_all_authorizer_permits_claims() {
        let auth = AllowAllAuthorizer;
        auth.authorize_claim("alice", "github:pr:org/repo#42", "slack:C123:123.456")
            .await
            .unwrap();
    }
}
