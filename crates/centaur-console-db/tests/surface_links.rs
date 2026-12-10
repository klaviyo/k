//! DB-backed tests for `user_surface_links` (Option B non-login surface links).
//!
//! Set `CONSOLE_DB_TEST_DATABASE_URL` to a database migrated with
//! `cargo run -p centaur-console-db --example migrate -- <url>`.

use centaur_console_db::{
    SecretValues, Subject,
    areas::{
        auth_pages::{SsoIdentity, link_or_provision_user, provision_user_principal},
        automation::{apply_personal_ssh_key_grants, slack_policy_for_user},
        reconciliation,
        surface_links::{
            SurfaceLinkConflictReason, SurfaceLinkOutcome, SurfaceLinkSkipReason,
            VerifiedSurfaceClaim, ensure_verified_surface_link,
        },
    },
    build_config, find_console_user,
};
use serde_json::json;
use sqlx::PgPool;

mod common;

use common::database;

fn unique_hex() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn slack_uid(tag: &str) -> String {
    format!("U{}", tag.to_uppercase())
}

fn slack_tid(tag: &str) -> String {
    format!("T{}", tag.to_uppercase())
}

async fn seed_user(pool: &PgPool, email: &str, status: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO users (email, name, admin, status, created_at, updated_at) \
         VALUES ($1, 'Test User', false, $2, now(), now()) RETURNING id",
    )
    .bind(email)
    .bind(status)
    .fetch_one(pool)
    .await
    .expect("seed user")
}

async fn seed_sso_identity(
    pool: &PgPool,
    user_id: i64,
    provider: &str,
    subject: &str,
    email: &str,
    email_verified: bool,
    team_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO user_identities \
             (user_id, provider, subject, email, email_verified, team_id, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, now(), now())",
    )
    .bind(user_id)
    .bind(provider)
    .bind(subject)
    .bind(email)
    .bind(email_verified)
    .bind(team_id)
    .execute(pool)
    .await
    .expect("seed sso identity");
}

async fn seed_home_team(pool: &PgPool, team_id: &str, tag: &str) {
    sqlx::query(
        "INSERT INTO slack_bot_channels \
             (channel_id, team_id, name, bot_user_id, active, archived, private, \
              member_user_ids, created_at, updated_at) \
         VALUES ($1, $2, $3, 'UBOT00001', true, false, false, '{}', now(), now())",
    )
    .bind(format!("C{}", tag.to_uppercase()))
    .bind(team_id)
    .bind(format!("home-{tag}"))
    .execute(pool)
    .await
    .expect("seed home team");
}

async fn seed_slack_dm_principal(
    pool: &PgPool,
    foreign_id: &str,
    slack_user_id: &str,
    slack_team_id: &str,
    created_by_id: i64,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO principals \
             (foreign_id, name, kind, labels, slack_user_id, slack_team_id, created_by_id, \
              created_at, updated_at) \
         VALUES ($1, 'DM User', 'slack_dm', '{}', $2, $3, $4, now(), now()) \
         RETURNING id",
    )
    .bind(foreign_id)
    .bind(slack_user_id)
    .bind(slack_team_id)
    .bind(created_by_id)
    .fetch_one(pool)
    .await
    .expect("seed slack_dm principal")
}

async fn seed_oauth_credential(
    pool: &PgPool,
    tag: &str,
    provider: &str,
    owner_only: bool,
    owner_id: i64,
    provider_email: Option<&str>,
    host: &str,
) -> (i64, i64) {
    let app_id: i64 = sqlx::query_scalar(
        "INSERT INTO oauth_apps \
             (slug, provider, client_id, shared, owner_only, enabled, \
              always_available, labels, provider_config, allowed_scopes, created_by_id, \
              created_at, updated_at) \
         VALUES ($1, $2, 'cid', false, $3, true, true, '{}', '{}', '[]', $4, now(), now()) \
         RETURNING id",
    )
    .bind(format!("app-{tag}"))
    .bind(provider)
    .bind(owner_only)
    .bind(owner_id)
    .fetch_one(pool)
    .await
    .expect("seed oauth app");

    let cred_id: i64 = sqlx::query_scalar(
        "INSERT INTO broker_credentials \
             (foreign_id, name, oauth_app_id, token_endpoint, access_token, \
              provider_subject, provider_email, labels, created_by_id, dead, \
              created_at, updated_at) \
         VALUES ($1, $2, $3, 'https://idp.example/token', 'tok-plain', $4, $5, '{}', \
                 $6, false, now(), now()) \
         RETURNING id",
    )
    .bind(format!("cred-{tag}"))
    .bind(format!("Cred {tag}"))
    .bind(app_id)
    .bind(format!("sub-{tag}"))
    .bind(provider_email)
    .bind(owner_id)
    .fetch_one(pool)
    .await
    .expect("seed broker credential");

    let secret_id: i64 = sqlx::query_scalar(
        "INSERT INTO static_secrets \
             (foreign_id, name, inject_config, broker_credential_id, labels, \
              created_by_id, created_at, updated_at) \
         VALUES ($1, $2, '{\"header\":\"Authorization\"}', $3, '{}', $4, now(), now()) \
         RETURNING id",
    )
    .bind(format!("sec-{tag}"))
    .bind(format!("Secret {tag}"))
    .bind(cred_id)
    .bind(owner_id)
    .fetch_one(pool)
    .await
    .expect("seed static secret");

    sqlx::query(
        "INSERT INTO secret_sources \
             (static_secret_id, source_type, config, broker_credential_id, created_at, updated_at) \
         VALUES ($1, 'token_broker', '{}', $2, now(), now())",
    )
    .bind(secret_id)
    .bind(cred_id)
    .execute(pool)
    .await
    .expect("seed secret source");

    sqlx::query(
        "INSERT INTO request_rules (static_secret_id, host, position, created_at, updated_at) \
         VALUES ($1, $2, 0, now(), now())",
    )
    .bind(secret_id)
    .bind(host)
    .execute(pool)
    .await
    .expect("seed request rule");

    (cred_id, secret_id)
}

#[tokio::test]
async fn surface_links_constraints_and_sync_config_cache_triggers() {
    let Some(pool) = database().await else {
        return;
    };
    let tag = unique_hex();
    let user_a = seed_user(&pool, &format!("a-{tag}@example.com"), "active").await;
    let user_b = seed_user(&pool, &format!("b-{tag}@example.com"), "active").await;
    let subject_1 = slack_uid(&format!("1{tag}"));
    let subject_2 = slack_uid(&format!("2{tag}"));
    let team_id = slack_tid(&tag);

    let dm_principal =
        seed_slack_dm_principal(&pool, &format!("dm-{tag}"), &subject_1, &team_id, user_a).await;
    let console_principal: i64 = sqlx::query_scalar(
        "INSERT INTO principals \
             (foreign_id, name, kind, labels, console_user_id, created_by_id, \
              created_at, updated_at) \
         VALUES ($1, 'Console User', 'console_user', '{}', $2, $2, now(), now()) \
         RETURNING id",
    )
    .bind(format!("cu-{tag}"))
    .bind(user_a)
    .fetch_one(&pool)
    .await
    .expect("seed console_user principal");

    let version = |pid: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT sync_config_cache_version FROM principals WHERE id = $1",
            )
            .bind(pid)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    let dm_v0 = version(dm_principal).await;
    let cu_v0 = version(console_principal).await;

    // Invalid source rejected by CHECK constraint.
    let bad_source = sqlx::query(
        "INSERT INTO user_surface_links \
             (user_id, provider, subject, team_id, email, source) \
         VALUES ($1, 'slack', $2, $3, 'a@example.com', 'untrusted_source')",
    )
    .bind(user_a)
    .bind(&subject_1)
    .bind(&team_id)
    .execute(&pool)
    .await;
    assert!(
        bad_source.is_err(),
        "CHECK constraint must reject unknown source"
    );

    // Valid insert succeeds and bumps sync_config_cache_version on BOTH principals.
    let link_id: i64 = sqlx::query_scalar(
        "INSERT INTO user_surface_links \
             (user_id, provider, subject, team_id, email, source) \
         VALUES ($1, 'slack', $2, $3, 'a@example.com', 'verified_email_match') \
         RETURNING id",
    )
    .bind(user_a)
    .bind(&subject_1)
    .bind(&team_id)
    .fetch_one(&pool)
    .await
    .expect("insert surface link");

    let dm_v1 = version(dm_principal).await;
    let cu_v1 = version(console_principal).await;
    assert!(
        dm_v1 > dm_v0,
        "INSERT trigger must bump slack_dm cache version"
    );
    assert!(
        cu_v1 > cu_v0,
        "INSERT trigger must bump console_user cache version"
    );

    // UNIQUE (provider, subject): a second user cannot steal the same Slack subject.
    let dup_subject = sqlx::query(
        "INSERT INTO user_surface_links \
             (user_id, provider, subject, team_id, email, source) \
         VALUES ($1, 'slack', $2, $3, 'b@example.com', 'admin_link')",
    )
    .bind(user_b)
    .bind(&subject_1)
    .bind(&team_id)
    .execute(&pool)
    .await;
    assert!(
        dup_subject.is_err(),
        "UNIQUE (provider, subject) must reject attaching one subject to two users"
    );

    // UNIQUE (user_id, provider): one user cannot simultaneously hold two Slack subjects.
    let dup_user_provider = sqlx::query(
        "INSERT INTO user_surface_links \
             (user_id, provider, subject, team_id, email, source) \
         VALUES ($1, 'slack', $2, $3, 'a@example.com', 'admin_link')",
    )
    .bind(user_a)
    .bind(&subject_2)
    .bind(&team_id)
    .execute(&pool)
    .await;
    assert!(
        dup_user_provider.is_err(),
        "UNIQUE (user_id, provider) must reject two Slack subjects on one user"
    );

    // UPDATE trigger bumps both principals.
    sqlx::query(
        "UPDATE user_surface_links SET source = 'admin_link', updated_at = now() WHERE id = $1",
    )
    .bind(link_id)
    .execute(&pool)
    .await
    .expect("update surface link");
    let dm_v2 = version(dm_principal).await;
    let cu_v2 = version(console_principal).await;
    assert!(
        dm_v2 > dm_v1,
        "UPDATE trigger must bump slack_dm cache version"
    );
    assert!(
        cu_v2 > cu_v1,
        "UPDATE trigger must bump console_user cache version"
    );

    // DELETE trigger bumps both principals.
    sqlx::query("DELETE FROM user_surface_links WHERE id = $1")
        .bind(link_id)
        .execute(&pool)
        .await
        .expect("delete surface link");
    let dm_v3 = version(dm_principal).await;
    let cu_v3 = version(console_principal).await;
    assert!(
        dm_v3 > dm_v2,
        "DELETE trigger must bump slack_dm cache version"
    );
    assert!(
        cu_v3 > cu_v2,
        "DELETE trigger must bump console_user cache version"
    );
}

#[tokio::test]
async fn link_or_provision_user_never_logs_in_via_user_surface_links() {
    let Some(pool) = database().await else {
        return;
    };
    let tag = unique_hex();
    let victim_email = format!("victim-{tag}@example.com");
    let attacker_email = format!("attacker-{tag}@example.com");
    let victim_id = seed_user(&pool, &victim_email, "active").await;
    let slack_subject = slack_uid(&tag);
    let team_id = slack_tid(&tag);

    // Victim has a non-login surface link for Slack, NOT a `user_identities` row.
    sqlx::query(
        "INSERT INTO user_surface_links \
             (user_id, provider, subject, team_id, email, source) \
         VALUES ($1, 'slack', $2, $3, $4, 'verified_email_match')",
    )
    .bind(victim_id)
    .bind(&slack_subject)
    .bind(&team_id)
    .bind(&victim_email)
    .execute(&pool)
    .await
    .expect("seed surface link");

    // An SSO login presenting `(provider='slack', subject=slack_subject)` with
    // unverified email MUST NOT resolve to `victim_id` through `user_surface_links`!
    let identity = SsoIdentity {
        subject: slack_subject,
        email: Some(attacker_email.clone()),
        email_verified: false,
        name: Some("Attacker".to_owned()),
        team_id: Some(team_id),
        groups: Vec::new(),
    };
    let logged_in = link_or_provision_user(&pool, "slack", &identity, false, false)
        .await
        .expect("provision separate account");
    assert_ne!(
        logged_in.id, victim_id,
        "surface links must NEVER authenticate a Console login"
    );
    assert_eq!(logged_in.email, attacker_email);
}

#[tokio::test]
async fn okta_user_surface_link_enables_owner_only_oauth_github_ssh_tasks_and_console_metadata() {
    let Some(pool) = database().await else {
        return;
    };
    let tag = unique_hex();
    let work_email = format!("ada-{tag}@example.com");
    let personal_github_email = format!("ada-personal-{tag}@personal.example");
    let slack_user = slack_uid(&tag);
    let home_team = slack_tid(&tag);

    seed_home_team(&pool, &home_team, &tag).await;
    let user_id = seed_user(&pool, &work_email, "active").await;
    seed_sso_identity(
        &pool,
        user_id,
        "okta",
        &format!("okta-sub-{tag}"),
        &work_email,
        true,
        None,
    )
    .await;

    // Seed pre-existing `slack_dm` principal (simulating preapproved_only / pre-existing DM)
    // and pre-existing `console_user` principal (with no Slack metadata yet).
    let dm_principal = seed_slack_dm_principal(
        &pool,
        &format!("dm-okta-{tag}"),
        &slack_user,
        &home_team,
        user_id,
    )
    .await;
    let user = find_console_user(&pool, user_id)
        .await
        .unwrap()
        .expect("console user exists");
    let console_principal = provision_user_principal(&pool, &user)
        .await
        .expect("provision console_user principal");

    // Seed owner-only OAuth credential (e.g., personal MCP connector) and non-work-email GitHub credential.
    let (_mcp_cred, mcp_secret) = seed_oauth_credential(
        &pool,
        &format!("mcp-{tag}"),
        "custom",
        true,
        user_id,
        None,
        "owner-only.example.test",
    )
    .await;
    let (_gh_cred, gh_secret) = seed_oauth_credential(
        &pool,
        &format!("gh-{tag}"),
        "github",
        false,
        user_id,
        Some(&personal_github_email),
        "api.github.test",
    )
    .await;

    // Seed personal SSH key owned by the Okta user.
    let ssh_key_id: i64 = sqlx::query_scalar(
        "INSERT INTO ssh_key_secrets \
             (foreign_id, name, public_key, owner_id, labels, created_by_id, \
              created_at, updated_at) \
         VALUES ($1, 'Personal Key', 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyOnly', $2, \
                 '{}', $2, now(), now()) RETURNING id",
    )
    .bind(format!("ssh-{tag}"))
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("seed personal ssh key");

    // Before linking: no owner-only grant, no personal GitHub grant, no SSH grant, no Slack policy.
    let pre_policy = slack_policy_for_user(&pool, user_id).await.unwrap();
    assert_eq!(pre_policy.slack_user_id, None);
    let pre_grants: i64 = sqlx::query_scalar("SELECT count(*) FROM grants WHERE principal_id = $1")
        .bind(dm_principal)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pre_grants, 0);

    // Run typed ingress surface linking with matching domain allowlist.
    let claim = VerifiedSurfaceClaim::slack(&slack_user, &home_team, &work_email);
    let domains = vec!["example.com".to_owned()];
    let outcome = ensure_verified_surface_link(&pool, &claim, &domains)
        .await
        .expect("ensure surface link");
    assert!(
        matches!(
            outcome,
            SurfaceLinkOutcome::Linked {
                user_id: linked_uid,
                ssh_keys_granted,
                ..
            } if linked_uid == user_id && ssh_keys_granted >= 1
        ),
        "expected Linked outcome, got {outcome:?}"
    );

    // Repeat call hits read-only fast path (`AlreadyLinked`).
    let second = ensure_verified_surface_link(&pool, &claim, &domains)
        .await
        .expect("fast path");
    assert_eq!(second, SurfaceLinkOutcome::AlreadyLinked { user_id });

    // 1. `slack_dm` principal received `console_user_id`, owner-only grant,
    //    non-work-email GitHub grant, and personal SSH key grant atomically!
    let dm_console_user_id: Option<i64> =
        sqlx::query_scalar("SELECT console_user_id FROM principals WHERE id = $1")
            .bind(dm_principal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(dm_console_user_id, Some(user_id));

    let has_mcp_grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE principal_id = $1 AND static_secret_id = $2)",
    )
    .bind(dm_principal)
    .bind(mcp_secret)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        has_mcp_grant,
        "owner-only OAuth app must be granted to slack_dm"
    );

    let has_gh_grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE principal_id = $1 AND static_secret_id = $2)",
    )
    .bind(dm_principal)
    .bind(gh_secret)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        has_gh_grant,
        "non-work-email personal OAuth app must be granted to slack_dm"
    );

    let has_ssh_grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE principal_id = $1 AND ssh_key_secret_id = $2)",
    )
    .bind(dm_principal)
    .bind(ssh_key_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        has_ssh_grant,
        "personal SSH key must be granted to slack_dm atomically on link"
    );
    // Re-running `apply_personal_ssh_key_grants` directly is idempotent.
    assert_eq!(
        apply_personal_ssh_key_grants(&pool, user_id).await.unwrap(),
        0
    );

    // 2. `effective_credentials.sql` delivers BOTH secrets for `dm_principal`!
    let empty = json!([]);
    let labels = json!({});
    let subject = Subject {
        principal_id: dm_principal,
        principal: None,
        console_user_id: Some(user_id),
        console_user_email: Some(&work_email),
        slack_history_channel_ids: &empty,
        proxy_labels: &labels,
    };
    let config = build_config(&pool, SecretValues::Redacted, &subject, None, None)
        .await
        .expect("build effective config");
    let config_json = serde_json::to_value(&config.secrets).unwrap();
    let config_text = config_json.to_string();
    assert!(
        config_text.contains("owner-only.example.test"),
        "effective_credentials.sql must deliver owner-only secret via user_surface_links: {config_text}"
    );
    assert!(
        config_text.contains("api.github.test"),
        "effective_credentials.sql must deliver personal GitHub secret: {config_text}"
    );

    // 3. Scheduled task `slack_policy_for_user` resolves the Slack DM identity!
    let policy = slack_policy_for_user(&pool, user_id).await.unwrap();
    assert_eq!(policy.slack_user_id.as_deref(), Some(slack_user.as_str()));
    assert_eq!(policy.slack_team_id.as_deref(), Some(home_team.as_str()));

    // 4. `console_user` principal received Slack metadata (both from link backfill
    //    and via `provision_user_principal`).
    let (cu_slack_user, cu_slack_team): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT slack_user_id, slack_team_id FROM principals WHERE id = $1")
            .bind(console_principal.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cu_slack_user.as_deref(), Some(slack_user.as_str()));
    assert_eq!(cu_slack_team.as_deref(), Some(home_team.as_str()));

    // 5. No `provider='slack'` row was ever written to `user_identities`.
    let slack_login_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM user_identities WHERE user_id = $1 AND provider = 'slack'",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(slack_login_rows, 0);

    // 6. Conflicting team claim is refused without overwriting.
    let other_team = slack_tid(&format!("9{}", &tag[1..]));
    let conflict = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(&slack_user, &other_team, &work_email),
        &domains,
    )
    .await
    .expect("conflict check");
    assert_eq!(
        conflict,
        SurfaceLinkOutcome::Conflict {
            reason: SurfaceLinkConflictReason::TeamMismatch,
        }
    );

    // 7. Conflicting second Slack subject for same user is refused without overwriting.
    let second_subject = slack_uid(&format!("9{}", &tag[1..]));
    let second_subject_conflict = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(&second_subject, &home_team, &work_email),
        &domains,
    )
    .await
    .expect("dual subject conflict");
    assert_eq!(
        second_subject_conflict,
        SurfaceLinkOutcome::Conflict {
            reason: SurfaceLinkConflictReason::UserLinkedToOtherSubject,
        }
    );

    // 8. `reconciliation::connection_owner` recognizes ownership via `user_surface_links`,
    //    and refuses if a conflicting `user_identities` Slack row introduces ambiguity.
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        reconciliation::connection_owner(&mut conn, dm_principal, _mcp_cred)
            .await
            .unwrap()
    );
    seed_sso_identity(
        &pool,
        user_id,
        "slack",
        &second_subject,
        &work_email,
        true,
        Some(&other_team),
    )
    .await;
    assert!(
        !reconciliation::connection_owner(&mut conn, dm_principal, _mcp_cred)
            .await
            .unwrap(),
        "conflicting Slack identity across user_identities + user_surface_links must fail closed"
    );
    let ambiguous_config = build_config(&pool, SecretValues::Redacted, &subject, None, None)
        .await
        .expect("build ambiguous config");
    assert!(
        !serde_json::to_value(&ambiguous_config.secrets)
            .unwrap()
            .to_string()
            .contains("owner-only.example.test"),
        "effective_credentials.sql must enforce ambiguity across both tables"
    );
}

#[tokio::test]
async fn rejects_password_only_unverified_pending_disabled_wrong_domain_and_foreign_team_claims() {
    let Some(pool) = database().await else {
        return;
    };
    let tag = unique_hex();
    let home_team = slack_tid(&tag);
    let foreign_team = slack_tid(&format!("F{}", &tag[1..]));
    seed_home_team(&pool, &home_team, &tag).await;

    let domains = vec!["example.com".to_owned()];

    // 1. Password-only user (no `user_identities` row).
    let pw_email = format!("pw-{tag}@example.com");
    let _pw_user = seed_user(&pool, &pw_email, "active").await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(slack_uid(&format!("1{}", &tag[1..])), &home_team, &pw_email),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NoMatchingUser,
        }
    );

    // 2. Unverified SSO identity (`email_verified = false`).
    let unverified_email = format!("unv-{tag}@example.com");
    let unverified_user = seed_user(&pool, &unverified_email, "active").await;
    seed_sso_identity(
        &pool,
        unverified_user,
        "google",
        &format!("g-unv-{tag}"),
        &unverified_email,
        false,
        None,
    )
    .await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(
            slack_uid(&format!("2{}", &tag[1..])),
            &home_team,
            &unverified_email,
        ),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NoMatchingUser,
        }
    );

    // 3. Pending user with verified SSO identity.
    let pending_email = format!("pending-{tag}@example.com");
    let pending_user = seed_user(&pool, &pending_email, "pending").await;
    seed_sso_identity(
        &pool,
        pending_user,
        "okta",
        &format!("o-pend-{tag}"),
        &pending_email,
        true,
        None,
    )
    .await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(
            slack_uid(&format!("3{}", &tag[1..])),
            &home_team,
            &pending_email,
        ),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NoMatchingUser,
        }
    );

    // 4. Disabled user with verified SSO identity.
    let disabled_email = format!("disabled-{tag}@example.com");
    let disabled_user = seed_user(&pool, &disabled_email, "disabled").await;
    seed_sso_identity(
        &pool,
        disabled_user,
        "okta",
        &format!("o-dis-{tag}"),
        &disabled_email,
        true,
        None,
    )
    .await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(
            slack_uid(&format!("4{}", &tag[1..])),
            &home_team,
            &disabled_email,
        ),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NoMatchingUser,
        }
    );

    // 5. Wrong email domain (outside allowlist) even when verified Google SSO exists.
    let wrong_domain_email = format!("ext-{tag}@other.example");
    let wrong_domain_user = seed_user(&pool, &wrong_domain_email, "active").await;
    seed_sso_identity(
        &pool,
        wrong_domain_user,
        "google",
        &format!("g-ext-{tag}"),
        &wrong_domain_email,
        true,
        None,
    )
    .await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(
            slack_uid(&format!("5{}", &tag[1..])),
            &home_team,
            &wrong_domain_email,
        ),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::EmailDomainNotAllowed,
        }
    );

    // 6. Foreign Slack workspace (not in `slack_bot_channels`).
    let ok_email = format!("google-{tag}@example.com");
    let ok_user = seed_user(&pool, &ok_email, "active").await;
    seed_sso_identity(
        &pool,
        ok_user,
        "google",
        &format!("g-ok-{tag}"),
        &ok_email,
        true,
        None,
    )
    .await;
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(
            slack_uid(&format!("6{}", &tag[1..])),
            &foreign_team,
            &ok_email,
        ),
        &domains,
    )
    .await
    .unwrap();
    assert_eq!(
        res,
        SurfaceLinkOutcome::Skipped {
            reason: SurfaceLinkSkipReason::NotHomeTeam,
        }
    );

    // Confirm same Google SSO user DOES link when team is home team.
    let res = ensure_verified_surface_link(
        &pool,
        &VerifiedSurfaceClaim::slack(slack_uid(&format!("6{}", &tag[1..])), &home_team, &ok_email),
        &domains,
    )
    .await
    .unwrap();
    assert!(matches!(
        res,
        SurfaceLinkOutcome::Linked {
            user_id,
            ..
        } if user_id == ok_user
    ));
}
