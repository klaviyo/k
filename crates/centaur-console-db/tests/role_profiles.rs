//! DB-backed tests for role profiles: who may manage a role, what a write
//! stores, and what a principal's roles give a session.
//!
//! Set `CONSOLE_DB_TEST_DATABASE_URL` to a database migrated with
//! `cargo run -p centaur-console-db --example migrate -- <url>`. Each test inserts uniquely named rows, so tests can
//! share one database and run in parallel.

use centaur_console_db::areas::automation::{
    SkillsTab, catalog_skill, editable_skill, list_skills, role_linked_skill,
};
use centaur_console_db::areas::principals::{PrincipalError, PrincipalWrite, upsert_principal};
use centaur_console_db::areas::role_profiles::{
    RoleMemberWrite, RoleProfileWrite, RoleSkillDraft, add_role_member, can_edit_role,
    create_role_profile, create_role_skill, manageable_role_ids, remove_role_member, role_history,
    session_role_profile, show_role_skill, update_role_profile, update_role_skill,
};
use centaur_console_db::model::{ConsoleModel, Principal, Role, Skill};
use serde_json::json;
use sqlx::PgPool;

mod common;

use common::database;

struct Fixture {
    pool: PgPool,
    unique: String,
}

impl Fixture {
    async fn new() -> Option<Self> {
        Some(Self {
            pool: database().await?,
            unique: format!("{:016x}", rand::random::<u64>()),
        })
    }

    fn email(&self, label: &str) -> String {
        format!("{label}-{}@example.com", self.unique)
    }

    async fn user(&self, label: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO users (email, status, created_at, updated_at) \
             VALUES ($1, 'active', now(), now()) RETURNING id",
        )
        .bind(self.email(label))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// The Console principal of `user`, as the Console provisions it.
    async fn console_principal(&self, user: i64) -> i64 {
        let user = centaur_console_db::find_console_user(&self.pool, user)
            .await
            .unwrap()
            .unwrap();
        centaur_console_db::areas::auth_pages::provision_user_principal(&self.pool, &user)
            .await
            .unwrap()
            .id
    }

    async fn slack_principal(
        &self,
        label: &str,
        kind: &str,
        user: &str,
        channel: Option<&str>,
        by: i64,
    ) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO principals (foreign_id, name, kind, slack_user_id, slack_team_id, \
                 slack_channel_id, labels, created_by_id, created_at, updated_at) \
             VALUES ($1, 'Slack', $2, NULLIF($3, ''), 'T0EXAMPLE1', $4, '{}', $5, now(), now()) \
             RETURNING id",
        )
        .bind(format!("{label}-{}", self.unique))
        .bind(kind)
        .bind(user)
        .bind(channel)
        .bind(by)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn skill(&self, label: &str, owner: i64, visibility: &str, content: &str) -> String {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO skills (name, description, content, visibility, user_id, created_at, \
                 updated_at) VALUES ($1, $2, $3, $4, $5, now(), now()) RETURNING id",
        )
        .bind(format!("{label}-{}", self.unique))
        .bind(format!("Use {label}."))
        .bind(content)
        .bind(visibility)
        .bind(owner)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        Skill::oid(id)
    }

    async fn role(&self, creator: i64, body: serde_json::Value) -> i64 {
        let write: RoleProfileWrite = serde_json::from_value(body).unwrap();
        let payload = create_role_profile(&self.pool, &write, creator, false)
            .await
            .unwrap_or_else(|error| panic!("create role: {error:?}"));
        Role::decode_oid(&payload.id).unwrap()
    }
}

fn member(body: serde_json::Value) -> RoleMemberWrite {
    serde_json::from_value(body).unwrap()
}

#[tokio::test]
async fn the_creator_and_the_people_holding_a_role_may_edit_it() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let creator = fx.user("creator").await;
    let teammate = fx.user("teammate").await;
    let slack_only = fx.user("slack-only").await;
    let outsider = fx.user("outsider").await;
    fx.console_principal(creator).await;
    fx.console_principal(teammate).await;
    let slack_user = format!("U{}", fx.unique[..10].to_uppercase());
    let slack_dm = fx
        .slack_principal("dm", "slack_dm", &slack_user, None, creator)
        .await;
    sqlx::query(
        "INSERT INTO user_identities (user_id, provider, subject, team_id, created_at, updated_at) \
         VALUES ($1, 'slack', $2, 'T0EXAMPLE1', now(), now())",
    )
    .bind(slack_only)
    .bind(&slack_user)
    .execute(&fx.pool)
    .await
    .unwrap();
    let channel = format!("C{}", fx.unique[..10].to_uppercase());
    fx.slack_principal("channel", "slack_channel", "", Some(&channel), creator)
        .await;

    let role = fx.role(creator, json!({ "name": "Payments" })).await;
    assert!(can_edit_role(&fx.pool, role, creator).await.unwrap());
    assert!(!can_edit_role(&fx.pool, role, teammate).await.unwrap());

    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "email": fx.email("teammate") })),
        creator,
    )
    .await
    .unwrap();
    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "principal_id": Principal::oid(slack_dm) })),
        creator,
    )
    .await
    .unwrap();
    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "slack_channel_id": channel })),
        creator,
    )
    .await
    .unwrap();

    assert!(can_edit_role(&fx.pool, role, teammate).await.unwrap());
    // A person who has only ever used Slack edits through their Slack
    // identity once they sign in.
    assert!(can_edit_role(&fx.pool, role, slack_only).await.unwrap());
    // A channel holding the role makes nobody an editor.
    assert!(!can_edit_role(&fx.pool, role, outsider).await.unwrap());
    assert_eq!(
        manageable_role_ids(&fx.pool, teammate, false)
            .await
            .unwrap(),
        [role]
    );
    assert!(
        manageable_role_ids(&fx.pool, outsider, false)
            .await
            .unwrap()
            .is_empty()
    );

    // Holding a role that was not created here grants nothing: admins curate
    // those, and every Console user holds the shared `user-mcp` role.
    let curated: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, labels, created_by_id, created_at, updated_at) \
         VALUES ('Curated', '{}', $1, now(), now()) RETURNING id",
    )
    .bind(creator)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    add_role_member(
        &fx.pool,
        curated,
        &member(json!({ "email": fx.email("teammate") })),
        creator,
    )
    .await
    .unwrap();
    assert!(!can_edit_role(&fx.pool, curated, teammate).await.unwrap());
    assert!(!can_edit_role(&fx.pool, curated, creator).await.unwrap());

    // A default role is held by everyone, so membership stops granting edits.
    sqlx::query("UPDATE roles SET assign_by_default = true WHERE id = $1")
        .bind(role)
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(!can_edit_role(&fx.pool, role, creator).await.unwrap());
    assert!(!can_edit_role(&fx.pool, role, teammate).await.unwrap());
    sqlx::query("UPDATE roles SET assign_by_default = false WHERE id = $1")
        .bind(role)
        .execute(&fx.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_is_added_by_exactly_one_reference_that_resolves() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let creator = fx.user("creator").await;
    fx.console_principal(creator).await;
    let never_signed_in = fx.user("never-signed-in").await;
    let disabled = fx.user("disabled").await;
    sqlx::query("UPDATE users SET status = 'disabled' WHERE id = $1")
        .bind(disabled)
        .execute(&fx.pool)
        .await
        .unwrap();
    let role = fx.role(creator, json!({ "name": "Search" })).await;

    for body in [
        json!({}),
        json!({ "email": fx.email("creator"), "slack_channel_id": "C0000000001" }),
        json!({ "email": fx.email("disabled") }),
        json!({ "email": fx.email("nobody") }),
        json!({ "slack_channel_id": "not-a-channel" }),
    ] {
        let error = add_role_member(&fx.pool, role, &member(body.clone()), creator)
            .await
            .unwrap_err();
        assert!(
            matches!(error, PrincipalError::Validation(_)),
            "{body} should fail validation, got {error:?}"
        );
    }
    // A person who has never used the agent gets a Console principal on the
    // way in, and can edit from then on.
    assert!(
        !can_edit_role(&fx.pool, role, never_signed_in)
            .await
            .unwrap()
    );
    let added = add_role_member(
        &fx.pool,
        role,
        &member(json!({ "email": fx.email("never-signed-in") })),
        creator,
    )
    .await
    .unwrap();
    assert!(added);
    assert!(
        can_edit_role(&fx.pool, role, never_signed_in)
            .await
            .unwrap()
    );
    // Adding the same member twice is not a second assignment.
    let again = add_role_member(
        &fx.pool,
        role,
        &member(json!({ "email": fx.email("creator") })),
        creator,
    )
    .await
    .unwrap();
    assert!(!again);
}

#[tokio::test]
async fn writes_are_validated_and_recorded_in_the_history() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let creator = fx.user("creator").await;
    let other = fx.user("other").await;
    let creator_principal = fx.console_principal(creator).await;
    let shared = fx.skill("shared", other, "shared", "Shared text.").await;
    let own_private = fx.skill("own", creator, "private", "Private text.").await;
    let foreign_private = fx.skill("foreign", other, "private", "Not yours.").await;

    let role = fx
        .role(
            creator,
            json!({ "name": "Checkout", "harness": "codex", "repos": ["acme/checkout"] }),
        )
        .await;

    let update = |body: serde_json::Value| {
        let pool = fx.pool.clone();
        async move {
            let write: RoleProfileWrite = serde_json::from_value(body).unwrap();
            update_role_profile(&pool, role, &write, creator, false).await
        }
    };

    // Someone else's private skill is not there to link.
    let error = update(json!({ "skills": [{ "id": foreign_private, "always_apply": true }] }))
        .await
        .unwrap_err();
    assert!(matches!(error, PrincipalError::Validation(_)));

    // The actor's own private skill links either way: the role gives the
    // session the skill, so it need not be applied in full.
    let saved = update(json!({
        "model": "model-a",
        "reasoning_effort": "high",
        "skills": [{ "id": shared }, { "id": own_private }],
    }))
    .await
    .unwrap();
    assert_eq!(saved.harness.as_deref(), Some("codex"));
    assert_eq!(saved.model.as_deref(), Some("model-a"));
    assert_eq!(saved.repos, ["acme/checkout"]);
    assert_eq!(saved.skills.len(), 2);
    assert_eq!(saved.members.len(), 1);

    // A write that changes nothing adds no history.
    update(json!({ "model": "model-a" })).await.unwrap();
    remove_role_member(&fx.pool, role, &Principal::oid(creator_principal), creator)
        .await
        .unwrap();
    // The creator keeps the role after leaving it.
    assert!(can_edit_role(&fx.pool, role, creator).await.unwrap());

    let history = role_history(&fx.pool, role, 50).await.unwrap();
    let actions: Vec<&str> = history.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(actions, ["member_removed", "updated", "created"]);
    assert_eq!(
        history[1].detail["changed"],
        json!(["model", "reasoning_effort", "skills"])
    );
    assert_eq!(
        history[1].actor_email.as_deref(),
        Some(fx.email("creator").as_str())
    );
}

#[tokio::test]
async fn a_session_takes_settings_from_one_role_and_skills_from_all() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let admin = fx.user("admin").await;
    fx.console_principal(admin).await;
    let channel = format!("C{}", fx.unique[..10].to_uppercase());
    let channel_principal = fx
        .slack_principal("channel", "slack_channel", "", Some(&channel), admin)
        .await;
    let foreign_id = format!("channel-{}", fx.unique);
    let applied = fx
        .skill("applied", admin, "private", "Always do this.")
        .await;
    let listed = fx.skill("listed", admin, "shared", "Read on demand.").await;
    let baseline = fx
        .skill("baseline", admin, "shared", "Everyone follows this.")
        .await;

    // No roles: nothing to add.
    assert!(
        session_role_profile(&fx.pool, &foreign_id)
            .await
            .unwrap()
            .skills
            .is_empty()
    );

    let older = fx
        .role(admin, json!({ "name": "Older", "model": "older-model" }))
        .await;
    let newer = fx
        .role(
            admin,
            json!({
                "name": "Newer",
                "harness": "claudecode",
                "model": "newer-model",
                "skills": [{ "id": applied, "always_apply": true }, { "id": listed }],
            }),
        )
        .await;
    let default_role = fx
        .role(admin, json!({ "name": "Baseline", "model": "baseline-model", "skills": [{ "id": baseline }] }))
        .await;
    for role in [older, newer] {
        add_role_member(
            &fx.pool,
            role,
            &member(json!({ "slack_channel_id": channel })),
            admin,
        )
        .await
        .unwrap();
    }

    // By OID and by foreign id alike, the most recently assigned role's
    // settings win and both roles' skills arrive.
    for ident in [Principal::oid(channel_principal), foreign_id.clone()] {
        let profile = session_role_profile(&fx.pool, &ident).await.unwrap();
        assert_eq!(profile.role_name.as_deref(), Some("Newer"));
        assert_eq!(profile.harness.as_deref(), Some("claudecode"));
        assert_eq!(profile.model.as_deref(), Some("newer-model"));
        let skills: Vec<(&str, Option<&str>)> = profile
            .skills
            .iter()
            .map(|skill| {
                (
                    skill.name.split('-').next().unwrap(),
                    skill.content.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            skills,
            [("applied", Some("Always do this.")), ("listed", None)]
        );
    }

    // A default role reaches a principal that was never assigned it, and its
    // settings apply only where no directly held role sets any.
    sqlx::query("UPDATE roles SET assign_by_default = true WHERE id = $1")
        .bind(default_role)
        .execute(&fx.pool)
        .await
        .unwrap();
    let profile = session_role_profile(&fx.pool, &foreign_id).await.unwrap();
    assert_eq!(profile.model.as_deref(), Some("newer-model"));
    assert_eq!(profile.skills.len(), 3);
    let bare = fx
        .slack_principal("bare", "slack_channel", "", Some("C0BARE00001"), admin)
        .await;
    let profile = session_role_profile(&fx.pool, &Principal::oid(bare))
        .await
        .unwrap();
    assert_eq!(profile.role_name.as_deref(), Some("Baseline"));
    assert_eq!(profile.model.as_deref(), Some("baseline-model"));
    sqlx::query("UPDATE roles SET assign_by_default = false WHERE id = $1")
        .bind(default_role)
        .execute(&fx.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_skill_created_on_a_role_is_reached_only_through_the_role() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let creator = fx.user("creator").await;
    let outsider = fx.user("outsider").await;
    fx.console_principal(creator).await;
    let outsider_principal = fx.console_principal(outsider).await;
    let channel = format!("C{}", fx.unique[..10].to_uppercase());
    let channel_principal = fx
        .slack_principal("channel", "slack_channel", "", Some(&channel), creator)
        .await;
    let role = fx.role(creator, json!({ "name": "Checkout" })).await;
    let other_role = fx.role(outsider, json!({ "name": "Search" })).await;

    let name = format!("rollback-{}", fx.unique);
    let draft: RoleSkillDraft = serde_json::from_value(json!({
        "name": name,
        "description": "How to roll back.",
        "instructions": "Revert the deploy.",
    }))
    .unwrap();
    let skill = create_role_skill(&fx.pool, role, &draft, creator)
        .await
        .unwrap();
    let profile = update_role_profile(&fx.pool, role, &RoleProfileWrite::default(), creator, false)
        .await
        .unwrap();
    assert_eq!(profile.skills.len(), 1);
    assert!(profile.skills[0].owned);
    assert!(!profile.skills[0].always_apply);

    // Not in the catalog for anyone, its author included, and not editable
    // through the skills area.
    for viewer in [creator, outsider] {
        assert!(
            catalog_skill(&fx.pool, Some(viewer), &skill.id)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        editable_skill(&fx.pool, creator, &skill.id)
            .await
            .unwrap()
            .is_none()
    );
    for tab in [SkillsTab::Mine, SkillsTab::Directory, SkillsTab::Catalog] {
        let listed = list_skills(&fx.pool, Some(creator), tab, None)
            .await
            .unwrap();
        assert!(listed.iter().all(|listed| listed.name != name));
    }

    // Another role can neither read nor link it.
    assert!(
        show_role_skill(&fx.pool, other_role, &skill.id)
            .await
            .is_err()
    );
    let link: RoleProfileWrite =
        serde_json::from_value(json!({ "skills": [{ "id": skill.id }] })).unwrap();
    let error = update_role_profile(&fx.pool, other_role, &link, outsider, true)
        .await
        .unwrap_err();
    assert!(matches!(error, PrincipalError::Validation(_)));

    // A session reads it by name once its principal holds the role.
    assert!(
        role_linked_skill(&fx.pool, channel_principal, &name)
            .await
            .unwrap()
            .is_none()
    );
    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "slack_channel_id": channel })),
        creator,
    )
    .await
    .unwrap();
    let read = role_linked_skill(&fx.pool, channel_principal, &name)
        .await
        .unwrap()
        .expect("the role gives the channel the skill");
    assert_eq!(read.content, "Revert the deploy.");
    assert!(
        role_linked_skill(&fx.pool, outsider_principal, &name)
            .await
            .unwrap()
            .is_none()
    );

    // Editing goes through the role; a stale lock version is refused.
    let edit: RoleSkillDraft = serde_json::from_value(json!({
        "instructions": "Revert, then page the owner.",
        "lock_version": skill.lock_version,
    }))
    .unwrap();
    let edited = update_role_skill(&fx.pool, role, &skill.id, &edit, creator)
        .await
        .unwrap();
    assert_eq!(edited.instructions, "Revert, then page the owner.");
    assert_eq!(edited.name, name);
    let error = update_role_skill(&fx.pool, role, &skill.id, &edit, creator)
        .await
        .unwrap_err();
    assert!(matches!(error, PrincipalError::Validation(_)));

    // Leaving it out of the role's skills deletes it.
    let cleared: RoleProfileWrite = serde_json::from_value(json!({ "skills": [] })).unwrap();
    update_role_profile(&fx.pool, role, &cleared, creator, false)
        .await
        .unwrap();
    assert!(show_role_skill(&fx.pool, role, &skill.id).await.is_err());
    assert!(
        role_linked_skill(&fx.pool, channel_principal, &name)
            .await
            .unwrap()
            .is_none()
    );
}

async fn role_holders(pool: &PgPool, role: i64, principals: &[i64]) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT principal_id FROM principal_roles WHERE role_id = $1 \
         AND principal_id = ANY($2) ORDER BY principal_id",
    )
    .bind(role)
    .bind(principals)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_channel_binding_covers_every_principal_for_the_channel() {
    let Some(fx) = Fixture::new().await else {
        return;
    };
    let creator = fx.user("creator").await;
    fx.console_principal(creator).await;
    let role = fx.role(creator, json!({ "name": "Checkout" })).await;

    // Two principals name one channel (with and without the workspace).
    let channel = format!("C{}", fx.unique[..10].to_uppercase());
    let scoped = fx
        .slack_principal("scoped", "slack_channel", "", Some(&channel), creator)
        .await;
    let plain = fx
        .slack_principal("plain", "slack_channel", "", Some(&channel), creator)
        .await;
    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "slack_channel_id": channel.to_lowercase() })),
        creator,
    )
    .await
    .unwrap();
    assert_eq!(
        role_holders(&fx.pool, role, &[scoped, plain]).await,
        [scoped, plain]
    );
    let profile = update_role_profile(&fx.pool, role, &RoleProfileWrite::default(), creator, false)
        .await
        .unwrap();
    let listed = profile
        .members
        .iter()
        .filter(|member| member.slack_channel_id.as_deref() == Some(channel.as_str()))
        .count();
    assert_eq!(listed, 1, "the channel is listed once");

    // A principal the ingress creates later for the channel takes the role.
    let write: PrincipalWrite = serde_json::from_value(json!({
        "foreign_id": format!("late-{}", fx.unique),
        "kind": "slack_channel",
        "slack_channel_id": channel,
    }))
    .unwrap();
    let (late, _) = upsert_principal(&fx.pool, &format!("late-{}", fx.unique), &write, creator)
        .await
        .unwrap();
    let late = late.row.id;
    assert_eq!(role_holders(&fx.pool, role, &[late]).await, [late]);

    // Unbinding through any of them unbinds all of them.
    remove_role_member(&fx.pool, role, &Principal::oid(plain), creator)
        .await
        .unwrap();
    assert!(
        role_holders(&fx.pool, role, &[scoped, plain, late])
            .await
            .is_empty()
    );

    // A channel the agent has not been used in gets the principal the Slack
    // ingress will look up.
    let fresh = format!("C{}", fx.unique[6..16].to_uppercase());
    add_role_member(
        &fx.pool,
        role,
        &member(json!({ "slack_channel_id": fresh })),
        creator,
    )
    .await
    .unwrap();
    let created: i64 = sqlx::query_scalar(
        "SELECT id FROM principals WHERE foreign_id = $1 AND kind = 'slack_channel' \
         AND slack_channel_id = $2",
    )
    .bind(format!("slack-channel-{}", fresh.to_lowercase()))
    .bind(&fresh)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(role_holders(&fx.pool, role, &[created]).await, [created]);

    let error = add_role_member(
        &fx.pool,
        role,
        &member(json!({ "slack_channel_id": "general" })),
        creator,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, PrincipalError::Validation(_)));
}
