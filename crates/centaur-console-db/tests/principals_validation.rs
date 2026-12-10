//! The principals area's validation against a Postgres database holding
//! Console's schema.
//!
//! Set `CONSOLE_DB_TEST_DATABASE_URL` to a database migrated with
//! `cargo run -p centaur-console-db --example migrate -- <url>`. Every test creates uniquely named rows and removes
//! them again.
//!
//! These tests pin what the write paths accept and reject: the field rules are
//! `garde` validators on the request, while `foreign_id` uniqueness, a stored
//! non-hash `labels`, and the changed-field conditions stay in the write path.

use centaur_console_db::{
    VerifiedSlackClaim,
    areas::principals::{
        Grantee, PermissionWrite, PrincipalError, PrincipalPersistOptions, PrincipalWrite,
        RoleWrite, create_principal, create_role, link_existing_slack_dm_principal,
        link_existing_slack_dm_principal_with_domains, replace_slack_channel_permissions,
        upsert_principal, upsert_principal_with_claim, upsert_principal_with_options, upsert_role,
    },
    model::{ConsoleModel, Principal as PrincipalModel, Role as RoleModel},
};
use sqlx::PgPool;

mod common;

use common::database;

struct Fixture {
    pool: PgPool,
    unique: String,
    user_id: i64,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let pool = database().await?;
        let unique = format!("{:016x}", rand::random::<u64>());
        let user_id: i64 = sqlx::query_scalar(
            "INSERT INTO users (email, name, admin, status, created_at, updated_at) \
             VALUES ($1, $2, true, 'active', now(), now()) RETURNING id",
        )
        .bind(format!("validation-{unique}@example.com"))
        .bind(format!("Validation {unique}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        Some(Self {
            pool,
            unique,
            user_id,
        })
    }

    fn name(&self, suffix: &str) -> String {
        format!("validation-{}-{suffix}", self.unique)
    }

    async fn seed_home_team(&self, team_id: &str) {
        sqlx::query(
            "INSERT INTO slack_bot_channels \
             (team_id, channel_id, bot_user_id, name, private, archived, active, created_at, updated_at) \
             VALUES ($1, $2, 'UBOT00001', 'general', false, false, true, now(), now()) \
             ON CONFLICT (team_id, channel_id) DO NOTHING",
        )
        .bind(team_id)
        .bind(format!("C{}", self.unique[..10].to_uppercase()))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn insert_user(&self, email: &str, status: &str, password_digest: Option<&str>) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO users (email, name, admin, status, password_digest, created_at, updated_at) \
             VALUES ($1, 'Test User', false, $2, $3, now(), now()) RETURNING id",
        )
        .bind(email)
        .bind(status)
        .bind(password_digest)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn insert_identity(
        &self,
        user_id: i64,
        provider: &str,
        subject: &str,
        email: &str,
        email_verified: bool,
    ) {
        sqlx::query(
            "INSERT INTO user_identities (user_id, provider, subject, email, email_verified, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, now(), now())",
        )
        .bind(user_id)
        .bind(provider)
        .bind(subject)
        .bind(email)
        .bind(email_verified)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn cleanup_users_and_teams(&self, extra_user_ids: &[i64], team_ids: &[&str]) {
        for &uid in extra_user_ids {
            sqlx::query(
                "DELETE FROM grants WHERE principal_id IN (SELECT id FROM principals WHERE console_user_id = $1 OR created_by_id = $1)",
            )
            .bind(uid)
            .execute(&self.pool)
            .await
            .unwrap();
            sqlx::query(
                "DELETE FROM secret_sources WHERE broker_credential_id IN (SELECT id FROM broker_credentials WHERE created_by_id = $1)",
            )
            .bind(uid)
            .execute(&self.pool)
            .await
            .unwrap();
            sqlx::query(
                "DELETE FROM static_secrets WHERE broker_credential_id IN (SELECT id FROM broker_credentials WHERE created_by_id = $1)",
            )
            .bind(uid)
            .execute(&self.pool)
            .await
            .unwrap();
            sqlx::query("DELETE FROM broker_credentials WHERE created_by_id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM oauth_apps WHERE created_by_id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await
                .unwrap();
            sqlx::query("UPDATE principals SET console_user_id = NULL WHERE console_user_id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM user_identities WHERE user_id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await
                .unwrap();
        }
        sqlx::query(
            "DELETE FROM grants WHERE principal_id IN (SELECT id FROM principals WHERE created_by_id = $1)",
        )
        .bind(self.user_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM user_identities WHERE user_id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "DELETE FROM secret_sources WHERE broker_credential_id IN (SELECT id FROM broker_credentials WHERE created_by_id = $1)",
        )
        .bind(self.user_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM static_secrets WHERE broker_credential_id IN (SELECT id FROM broker_credentials WHERE created_by_id = $1)",
        )
        .bind(self.user_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM broker_credentials WHERE created_by_id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM oauth_apps WHERE created_by_id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
        self.cleanup().await;
        for &uid in extra_user_ids {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await
                .unwrap();
        }
        for team_id in team_ids {
            sqlx::query("DELETE FROM slack_bot_channels WHERE team_id = $1")
                .bind(team_id)
                .execute(&self.pool)
                .await
                .unwrap();
        }
    }

    async fn cleanup(&self) {
        sqlx::query(
            "DELETE FROM principal_roles WHERE principal_id IN \
             (SELECT id FROM principals WHERE created_by_id = $1) \
             OR role_id IN (SELECT id FROM roles WHERE created_by_id = $1)",
        )
        .bind(self.user_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM slack_channel_permissions WHERE principal_id IN \
                     (SELECT id FROM principals WHERE created_by_id = $1)",
        )
        .bind(self.user_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM principals WHERE created_by_id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM roles WHERE created_by_id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(self.user_id)
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

fn keys(errors: PrincipalError) -> Vec<String> {
    let PrincipalError::Validation(errors) = errors else {
        panic!("expected a validation failure, got {errors:?}");
    };
    let mut keys: Vec<String> = errors
        .entries()
        .map(|(attribute, _)| attribute.to_owned())
        .collect();
    keys.sort();
    keys
}

/// A principal whose every field rule fails is rejected and writes nothing.
#[tokio::test]
async fn a_principal_write_rejects_every_failing_field() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let write = PrincipalWrite {
        foreign_id: Some("not url safe".to_owned()),
        kind: Some(None),
        sandbox_repo_cache: Some(Some("some".to_owned())),
        slack_user_id: Some(Some("bogus".to_owned())),
        slack_channel_id: Some(Some("bogus".to_owned())),
        slack_team_id: Some(Some("bogus".to_owned())),
        slack_email: Some(Some("bogus".to_owned())),
        ..PrincipalWrite::default()
    };
    let errors = create_principal(&fixture.pool, &write, fixture.user_id)
        .await
        .unwrap_err();
    assert_eq!(
        keys(errors),
        [
            "foreign_id",
            "kind",
            "sandbox_repo_cache",
            "slack_channel_id",
            "slack_email",
            "slack_team_id",
            "slack_user_id",
        ]
    );

    // Nothing was written.
    let created: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE created_by_id = $1")
            .bind(fixture.user_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(created, 0);

    // The reserved opaque-id prefix is rejected too.
    let write = PrincipalWrite {
        foreign_id: Some(format!("prn_{}", fixture.unique)),
        ..PrincipalWrite::default()
    };
    let errors = create_principal(&fixture.pool, &write, fixture.user_id)
        .await
        .unwrap_err();
    assert_eq!(keys(errors), ["foreign_id"]);

    // A duplicate foreign_id needs the database, so it is merged with the
    // request's own errors.
    let foreign_id = fixture.name("taken");
    create_principal(
        &fixture.pool,
        &PrincipalWrite {
            foreign_id: Some(foreign_id.clone()),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    let errors = create_principal(
        &fixture.pool,
        &PrincipalWrite {
            foreign_id: Some(foreign_id),
            kind: Some(Some("bogus".to_owned())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["foreign_id", "kind"]);

    fixture.cleanup().await;
}

/// A formatted field is re-validated only when the save changes it, so an
/// unrelated update of a row that already holds an unformatted value succeeds.
#[tokio::test]
async fn an_update_only_revalidates_the_fields_it_changes() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let foreign_id = fixture.name("stored");
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO principals (foreign_id, kind, labels, sandbox_repo_cache, slack_user_id, \
         created_by_id, created_at, updated_at) \
         VALUES ($1, 'slack_channel', '{}', 'all', 'bogus', $2, now(), now()) RETURNING id",
    )
    .bind(&foreign_id)
    .bind(fixture.user_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let oid = PrincipalModel::oid(id);

    // Renaming does not touch `slack_user_id`.
    let (view, was_new) = upsert_principal(
        &fixture.pool,
        &oid,
        &PrincipalWrite {
            name: Some(Some("Renamed".to_owned())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert!(!was_new);
    assert_eq!(view.row.name.as_deref(), Some("Renamed"));

    // Re-sending the stored value is not a change either.
    upsert_principal(
        &fixture.pool,
        &oid,
        &PrincipalWrite {
            slack_user_id: Some(Some("bogus".to_owned())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();

    // A new value is.
    let errors = upsert_principal(
        &fixture.pool,
        &oid,
        &PrincipalWrite {
            slack_user_id: Some(Some("still-bogus".to_owned())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["slack_user_id"]);

    fixture.cleanup().await;
}

/// Linking a console user by Slack email runs only when the upsert body carries
/// `slack_email`, targets a home-workspace `slack_dm` principal, and matches a
/// unique active Console user with a verified SSO identity. An unmatched or
/// absent email never flaps an existing link to `NULL`, and a conflicting email
/// never silently reassigns an existing link (explicit `console_user_id` admin
/// updates still control it).
#[tokio::test]
async fn a_slack_dm_upsert_links_console_user_only_from_an_explicit_email() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let team_id = format!("T{}", fixture.unique[..10].to_uppercase());
    let user_slack_id = format!("U{}", fixture.unique[..10].to_uppercase());
    fixture.seed_home_team(&team_id).await;

    let admin_email = format!("validation-{}@example.com", fixture.unique);
    let unmatched_email = format!("unmatched-{}@example.com", fixture.unique);
    fixture
        .insert_identity(
            fixture.user_id,
            "okta",
            &format!("okta-sub-{}", fixture.unique),
            &admin_email,
            true,
        )
        .await;
    let foreign_id = fixture.name("dm-link");

    let (view, was_new) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            kind: Some(Some("slack_dm".to_owned())),
            slack_user_id: Some(Some(user_slack_id.clone())),
            slack_team_id: Some(Some(team_id.clone())),
            slack_email: Some(Some(admin_email.clone())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert!(was_new);
    assert_eq!(view.row.console_user_id, Some(fixture.user_id));

    // An omitted email never re-runs the lookup, so the link survives.
    let (view, _) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            name: Some(Some("Renamed".to_owned())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert_eq!(view.row.console_user_id, Some(fixture.user_id));

    // A supplied unmatched email does not flap an existing link to NULL.
    let (view, _) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            slack_email: Some(Some(unmatched_email.clone())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert_eq!(view.row.console_user_id, Some(fixture.user_id));

    // An explicit null (or blank) email keeps the link too.
    let (view, _) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            slack_email: Some(None),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert_eq!(view.row.console_user_id, Some(fixture.user_id));

    // A direct console_user_id still sets and clears the link when explicitly
    // supplied (even if slack_email is also present).
    let (view, _) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            console_user_id: Some(None),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert_eq!(view.row.console_user_id, None);
    let (view, _) = upsert_principal(
        &fixture.pool,
        &foreign_id,
        &PrincipalWrite {
            console_user_id: Some(Some(fixture.user_id)),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert_eq!(view.row.console_user_id, Some(fixture.user_id));

    // Only a `slack_dm` principal has the Slack email bridge.
    let (view, was_new) = upsert_principal(
        &fixture.pool,
        &fixture.name("channel-link"),
        &PrincipalWrite {
            kind: Some(Some("slack_channel".to_owned())),
            slack_user_id: Some(Some(user_slack_id)),
            slack_team_id: Some(Some(team_id.clone())),
            slack_email: Some(Some(admin_email)),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    assert!(was_new);
    assert_eq!(view.row.console_user_id, None);

    fixture.cleanup_users_and_teams(&[], &[&team_id]).await;
}

/// Hardened Option A linking gates: only unique active users with a verified
/// SSO identity in the home Slack workspace and allowed domain link; conflicts
/// never silently reassign; owner-only and non-work-email personal OAuth apps
/// reconcile direct grants even when no principal column changed.
#[tokio::test]
async fn hardened_slack_dm_linking_gates_and_reconciliation() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let home_team = format!("T{}", fixture.unique[..10].to_uppercase());
    let foreign_team = format!("T9{}", fixture.unique[..9].to_uppercase());
    fixture.seed_home_team(&home_team).await;

    let okta_email = format!("okta-{}@corp.example", fixture.unique);
    let google_email = format!("google-{}@corp.example", fixture.unique);
    let password_email = format!("pw-{}@corp.example", fixture.unique);
    let unverified_email = format!("unv-{}@corp.example", fixture.unique);
    let pending_email = format!("pending-{}@corp.example", fixture.unique);
    let disabled_email = format!("disabled-{}@corp.example", fixture.unique);
    let wrong_domain_email = format!("other-{}@outside.example", fixture.unique);

    let okta_user = fixture.insert_user(&okta_email, "active", None).await;
    fixture
        .insert_identity(
            okta_user,
            "okta",
            &format!("okta-1-{}", fixture.unique),
            &okta_email,
            true,
        )
        .await;
    let google_user = fixture.insert_user(&google_email, "active", None).await;
    fixture
        .insert_identity(
            google_user,
            "google",
            &format!("goog-1-{}", fixture.unique),
            &google_email,
            true,
        )
        .await;
    let password_user = fixture
        .insert_user(&password_email, "active", Some("$2b$12$dummyhash"))
        .await;
    let unverified_user = fixture.insert_user(&unverified_email, "active", None).await;
    fixture
        .insert_identity(
            unverified_user,
            "okta",
            &format!("okta-unv-{}", fixture.unique),
            &unverified_email,
            false,
        )
        .await;
    let pending_user = fixture.insert_user(&pending_email, "pending", None).await;
    fixture
        .insert_identity(
            pending_user,
            "okta",
            &format!("okta-pnd-{}", fixture.unique),
            &pending_email,
            true,
        )
        .await;
    let disabled_user = fixture.insert_user(&disabled_email, "disabled", None).await;
    fixture
        .insert_identity(
            disabled_user,
            "okta",
            &format!("okta-dis-{}", fixture.unique),
            &disabled_email,
            true,
        )
        .await;
    let wrong_domain_user = fixture
        .insert_user(&wrong_domain_email, "active", None)
        .await;
    fixture
        .insert_identity(
            wrong_domain_user,
            "okta",
            &format!("okta-dom-{}", fixture.unique),
            &wrong_domain_email,
            true,
        )
        .await;

    let extra_users = [
        okta_user,
        google_user,
        password_user,
        unverified_user,
        pending_user,
        disabled_user,
        wrong_domain_user,
    ];
    let allowed_domains = vec!["corp.example".to_owned()];

    // 1. Disallowed users / foreign team / wrong domain must NOT link.
    for (idx, (team, email)) in [
        (home_team.as_str(), password_email.as_str()),
        (home_team.as_str(), unverified_email.as_str()),
        (home_team.as_str(), pending_email.as_str()),
        (home_team.as_str(), disabled_email.as_str()),
        (home_team.as_str(), wrong_domain_email.as_str()),
        (foreign_team.as_str(), okta_email.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        let slack_uid = format!("U{idx}{}", fixture.unique[..9].to_uppercase());
        let outcome = upsert_principal_with_options(
            &fixture.pool,
            &fixture.name(&format!("reject-{idx}")),
            &PrincipalWrite {
                kind: Some(Some("slack_dm".to_owned())),
                slack_user_id: Some(Some(slack_uid)),
                slack_team_id: Some(Some(team.to_owned())),
                slack_email: Some(Some(email.to_owned())),
                ..PrincipalWrite::default()
            },
            fixture.user_id,
            &PrincipalPersistOptions {
                force_reconcile: true,
                allowed_sso_domains: Some(&allowed_domains),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            outcome.view.row.console_user_id, None,
            "case {idx} ({team}, {email}) must not auto-link"
        );
    }

    // 2. Active Google SSO user links on home workspace.
    let google_slack_uid = format!("UG{}", fixture.unique[..9].to_uppercase());
    let google_outcome = upsert_principal_with_options(
        &fixture.pool,
        &fixture.name("google-dm"),
        &PrincipalWrite {
            kind: Some(Some("slack_dm".to_owned())),
            slack_user_id: Some(Some(google_slack_uid)),
            slack_team_id: Some(Some(home_team.clone())),
            slack_email: Some(Some(google_email.clone())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
        &PrincipalPersistOptions {
            force_reconcile: true,
            allowed_sso_domains: Some(&allowed_domains),
        },
    )
    .await
    .unwrap();
    assert_eq!(google_outcome.view.row.console_user_id, Some(google_user));

    // 3. Active Okta SSO user with an owner_only custom OAuth app + non-work-email
    //    personal GitHub OAuth credentials reconciles both direct grants.
    let owner_only_app_id: i64 = sqlx::query_scalar(
        "INSERT INTO oauth_apps \
         (slug, provider, client_id, allowed_scopes, provider_config, enabled, always_available, shared, owner_only, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, 'custom', 'cid', '[]'::jsonb, '{}'::jsonb, true, true, false, true, '{}'::jsonb, $2, now(), now()) RETURNING id",
    )
    .bind(format!("owner-only-{}", fixture.unique))
    .bind(fixture.user_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let owner_only_cred_id: i64 = sqlx::query_scalar(
        "INSERT INTO broker_credentials \
         (foreign_id, oauth_app_id, provider_subject, provider_email, access_token, token_endpoint, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'tok', 'https://auth.example.test/token', '{}'::jsonb, $5, now(), now()) RETURNING id",
    )
    .bind(format!("bcr-oo-{}", fixture.unique))
    .bind(owner_only_app_id)
    .bind(format!("owner-{okta_user}"))
    .bind(&okta_email)
    .bind(okta_user)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let owner_only_secret_id: i64 = sqlx::query_scalar(
        "INSERT INTO static_secrets \
         (foreign_id, name, broker_credential_id, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, 'Owner Only Token', $2, '{}'::jsonb, $3, now(), now()) RETURNING id",
    )
    .bind(format!("ssr-oo-{}", fixture.unique))
    .bind(owner_only_cred_id)
    .bind(okta_user)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let github_app_id: i64 = sqlx::query_scalar(
        "INSERT INTO oauth_apps \
         (slug, provider, client_id, allowed_scopes, provider_config, enabled, always_available, shared, owner_only, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, 'github', 'cid', '[]'::jsonb, '{}'::jsonb, true, true, false, false, '{}'::jsonb, $2, now(), now()) RETURNING id",
    )
    .bind(format!("github-{}", fixture.unique))
    .bind(fixture.user_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let github_cred_id: i64 = sqlx::query_scalar(
        "INSERT INTO broker_credentials \
         (foreign_id, oauth_app_id, provider_subject, provider_email, access_token, token_endpoint, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, $2, 'gh-123', 'personal-handle@personal.example', 'tok', 'https://github.com/login/oauth/access_token', '{}'::jsonb, $3, now(), now()) RETURNING id",
    )
    .bind(format!("bcr-gh-{}", fixture.unique))
    .bind(github_app_id)
    .bind(okta_user)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let github_secret_id: i64 = sqlx::query_scalar(
        "INSERT INTO static_secrets \
         (foreign_id, name, broker_credential_id, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, 'GitHub Token', $2, '{}'::jsonb, $3, now(), now()) RETURNING id",
    )
    .bind(format!("ssr-gh-{}", fixture.unique))
    .bind(github_cred_id)
    .bind(okta_user)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let okta_slack_uid = format!("UO{}", fixture.unique[..9].to_uppercase());
    let okta_fid = fixture.name("okta-dm");
    let claim = VerifiedSlackClaim::new(&okta_slack_uid, &home_team, &okta_email).unwrap();
    let outcome = upsert_principal_with_claim(
        &fixture.pool,
        &okta_fid,
        &PrincipalWrite {
            kind: Some(Some("slack_dm".to_owned())),
            slack_user_id: Some(Some(okta_slack_uid.clone())),
            slack_team_id: Some(Some(home_team.clone())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
        Some(&claim),
    )
    .await
    .unwrap();
    assert_eq!(outcome.view.row.console_user_id, Some(okta_user));
    assert!(
        outcome.grants_added,
        "first link must reconcile owner_only + personal GitHub grants"
    );

    let granted_secrets: Vec<i64> = sqlx::query_scalar(
        "SELECT static_secret_id FROM grants WHERE principal_id = $1 ORDER BY static_secret_id",
    )
    .bind(outcome.view.row.id)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        granted_secrets,
        vec![owner_only_secret_id, github_secret_id]
    );

    // 4. Subsequent identical upsert with claim reports grants_added = false.
    let second = upsert_principal_with_claim(
        &fixture.pool,
        &okta_fid,
        &PrincipalWrite {
            kind: Some(Some("slack_dm".to_owned())),
            slack_user_id: Some(Some(okta_slack_uid.clone())),
            slack_team_id: Some(Some(home_team.clone())),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
        Some(&claim),
    )
    .await
    .unwrap();
    assert!(!second.grants_added);

    // 5. Even when no principal field changes (`any_field_changed() == false`),
    //    a verified claim still runs reconciliation (e.g. if a grant was missing).
    sqlx::query("DELETE FROM grants WHERE principal_id = $1 AND static_secret_id = $2")
        .bind(outcome.view.row.id)
        .bind(owner_only_secret_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (relinked, grants_added) = link_existing_slack_dm_principal_with_domains(
        &fixture.pool,
        &okta_fid,
        &claim,
        Some(&allowed_domains),
    )
    .await
    .unwrap();
    assert_eq!(relinked.row.console_user_id, Some(okta_user));
    assert!(
        grants_added,
        "verified claim must not be skipped behind any_field_changed() early return"
    );

    // 6. Conflict protection: a claim carrying another active SSO user's email
    //    must NOT silently reassign console_user_id.
    let conflicting_claim =
        VerifiedSlackClaim::new(&okta_slack_uid, &home_team, &google_email).unwrap();
    let (after_conflict, _) =
        link_existing_slack_dm_principal(&fixture.pool, &okta_fid, &conflicting_claim)
            .await
            .unwrap();
    assert_eq!(after_conflict.row.console_user_id, Some(okta_user));

    fixture
        .cleanup_users_and_teams(&extra_users, &[&home_team])
        .await;
}

#[tokio::test]
async fn a_role_write_rejects_a_duplicate_or_unsafe_foreign_id_and_stored_labels() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let errors = create_role(
        &fixture.pool,
        &RoleWrite {
            foreign_id: Some("not url safe".to_owned()),
            ..RoleWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["foreign_id"]);

    let foreign_id = fixture.name("role-taken");
    create_role(
        &fixture.pool,
        &RoleWrite {
            foreign_id: Some(foreign_id.clone()),
            ..RoleWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    let errors = create_role(
        &fixture.pool,
        &RoleWrite {
            foreign_id: Some(foreign_id),
            ..RoleWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["foreign_id"]);

    // A row whose stored labels are not a hash cannot be replaced from the API
    // (the wire type is an object), so only a stored value reaches this rule.
    let stored_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (foreign_id, name, labels, assign_by_default, created_by_id, \
         created_at, updated_at) VALUES ($1, 'Stored', '[]', false, $2, now(), now()) \
         RETURNING id",
    )
    .bind(fixture.name("role-labels"))
    .bind(fixture.user_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let errors = upsert_role(
        &fixture.pool,
        &RoleModel::oid(stored_id),
        &RoleWrite {
            name: Some(Some("Renamed".to_owned())),
            ..RoleWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["labels"]);

    fixture.cleanup().await;
}

#[tokio::test]
async fn permission_rows_are_validated_after_normalization() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let view = create_principal(
        &fixture.pool,
        &PrincipalWrite {
            foreign_id: Some(fixture.name("permissions")),
            ..PrincipalWrite::default()
        },
        fixture.user_id,
    )
    .await
    .unwrap();
    let owner = Grantee::Principal(view.row.id);

    // A blank channel id and no enabled flag fail both rules.
    let errors = replace_slack_channel_permissions(
        &fixture.pool,
        owner,
        &[PermissionWrite {
            channel_id: Some("  ".to_owned()),
            ..PermissionWrite::default()
        }],
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["base", "channel_id"]);

    // Only the first failing row is reported: the payload renders one record.
    let errors = replace_slack_channel_permissions(
        &fixture.pool,
        owner,
        &[
            PermissionWrite {
                channel_id: Some("C0DIFFVALID1".to_owned()),
                upload_enabled: Some(true),
                ..PermissionWrite::default()
            },
            PermissionWrite {
                channel_id: Some("nope".to_owned()),
                upload_enabled: Some(true),
                ..PermissionWrite::default()
            },
            PermissionWrite {
                channel_id: Some("nope-too".to_owned()),
                upload_enabled: Some(true),
                ..PermissionWrite::default()
            },
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(keys(errors), ["channel_id"]);

    // A lower-case id is upper-cased before the format rule, so it passes.
    let rows = replace_slack_channel_permissions(
        &fixture.pool,
        owner,
        &[PermissionWrite {
            channel_id: Some(" c0diffvalid1 ".to_owned()),
            download_enabled: Some(true),
            ..PermissionWrite::default()
        }],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].channel_id, "C0DIFFVALID1");

    fixture.cleanup().await;
}

/// Concurrent first-time upserts of one foreign id (api-rs registers the same
/// Slack requester from parallel turns) all succeed and leave one row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_upserts_of_one_foreign_id_all_succeed() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_with((*fixture.pool.connect_options()).clone())
        .await
        .unwrap();

    let principal = fixture.name("race-principal");
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (pool, principal, user) = (pool.clone(), principal.clone(), fixture.user_id);
        tasks.spawn(async move {
            upsert_principal(
                &pool,
                &principal,
                &PrincipalWrite {
                    name: Some(Some("Race".to_owned())),
                    kind: Some(Some("workflow".to_owned())),
                    ..PrincipalWrite::default()
                },
                user,
            )
            .await
            .map(|(_, was_new)| was_new)
        });
    }
    let mut created = 0;
    while let Some(result) = tasks.join_next().await {
        created += usize::from(result.unwrap().expect("every upsert succeeds"));
    }
    assert_eq!(created, 1, "exactly one upsert creates the principal");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM principals WHERE foreign_id = $1")
        .bind(&principal)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);

    let role = fixture.name("race-role");
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (pool, role, user) = (pool.clone(), role.clone(), fixture.user_id);
        tasks.spawn(async move {
            upsert_role(
                &pool,
                &role,
                &RoleWrite {
                    name: Some(Some("Race".to_owned())),
                    ..RoleWrite::default()
                },
                user,
            )
            .await
            .map(|(_, was_new)| was_new)
        });
    }
    let mut created = 0;
    while let Some(result) = tasks.join_next().await {
        created += usize::from(result.unwrap().expect("every upsert succeeds"));
    }
    assert_eq!(created, 1, "exactly one upsert creates the role");

    fixture.cleanup().await;
}
