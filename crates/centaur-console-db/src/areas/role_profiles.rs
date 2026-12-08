//! Console's role profiles area: what a role adds to an agent's behaviour on
//! top of its grants. A role can carry run settings (harness, model, reasoning
//! effort, repos), linked Console skills, and a history of changes, and the
//! people who hold a role can manage it without being Console admins.
//!
//! Who may edit a role is derived from data the Console already keeps: the
//! role's creator, plus every Console user linked to a principal that holds
//! the role. That applies only to roles created here, which are labelled as
//! managed by their members; every other role, and any role assigned to
//! principals by default, stays admin-only.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

use crate::FieldErrors;
use crate::areas::automation::{
    Skill, SkillDraft, SkillWriteError, archive_skill, create_skill, skill_by_id, update_skill,
};
use crate::areas::principals::{PrincipalError, PrincipalWrite, Result, RoleRow, upsert_principal};
use crate::invalidate::{self, Scope};
use crate::model::{self, ConsoleModel};
use crate::timestamp;

/// The harness wire values a role may pin
/// (`centaur_session_core::HarnessType`).
pub const ROLE_HARNESS_TYPES: [&str; 7] = [
    "codex",
    "amp",
    "claudecode",
    "nanocode",
    "hermes",
    "pi",
    "omp",
];
/// The reasoning levels a role may pin, as Slack's `-rsn` flag spells them.
pub const ROLE_REASONING_LEVELS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
pub const ROLE_NAME_MAX_CHARS: usize = 120;
pub const ROLE_DESCRIPTION_MAX_CHARS: usize = 2000;
pub const ROLE_MODEL_MAX_CHARS: usize = 128;
pub const ROLE_REPOS_MAX: usize = 50;
pub const ROLE_SKILLS_MAX: usize = 50;
/// The most skill text a role gives an agent in full at session start.
pub const ROLE_ALWAYS_APPLY_MAX_BYTES: usize = 64 * 1024;

/// SQL: principal `p` is one of Console user `{user}`'s own principals, either
/// its Console principal or the Slack principal of one of its Slack
/// identities. A channel principal is never a person's.
fn principal_of_user(user: &str) -> String {
    format!(
        "(p.console_user_id = {user} OR (p.kind = 'slack_dm' \
           AND NULLIF(trim(p.slack_user_id), '') IS NOT NULL \
           AND NULLIF(trim(p.slack_team_id), '') IS NOT NULL \
           AND EXISTS (SELECT 1 FROM user_identities ui \
             WHERE ui.user_id = {user} AND ui.provider = 'slack' \
               AND lower(trim(ui.subject)) = lower(trim(p.slack_user_id)) \
               AND lower(trim(ui.team_id)) = lower(trim(p.slack_team_id)))))"
    )
}

/// The `managed-by` label value of a role its members manage. Roles created
/// here carry it. Holding any other role grants no edit rights: admins curate
/// those, and some (the per-user `user-mcp` role, default roles) are held by
/// everyone.
pub const MEMBER_MANAGED: &str = "members";

/// SQL: role `roles` may be edited by Console user `{user}` without admin
/// rights.
fn member_editable(user: &str) -> String {
    format!(
        "(NOT roles.assign_by_default AND roles.labels->>'managed-by' = '{MEMBER_MANAGED}' \
          AND (roles.created_by_id = {user} OR EXISTS ( \
           SELECT 1 FROM principal_roles pr JOIN principals p ON p.id = pr.principal_id \
           WHERE pr.role_id = roles.id AND {})))",
        principal_of_user(user)
    )
}

/// Whether `user_id` may edit `role_id` without admin rights.
pub async fn can_edit_role(pool: &PgPool, role_id: i64, user_id: i64) -> Result<bool> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM roles WHERE roles.id = $1 AND {})",
        member_editable("$2")
    )))
    .bind(role_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?)
}

// --- payloads --------------------------------------------------------------

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RoleSkillPayload {
    pub id: String,
    pub name: String,
    pub description: String,
    pub visibility: String,
    pub always_apply: bool,
    pub archived: bool,
    /// Whether the skill belongs to this role, rather than being a catalog
    /// skill the role links to.
    pub owned: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RoleMemberPayload {
    pub principal_id: String,
    pub foreign_id: Option<String>,
    pub name: Option<String>,
    pub kind: String,
    pub slack_channel_id: Option<String>,
    /// The channel's name, when it is a public channel the bot knows.
    pub slack_channel_name: Option<String>,
    /// The Console user this principal belongs to, when it is a person's.
    pub user_email: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RoleProfilePayload {
    pub id: String,
    pub foreign_id: Option<String>,
    pub name: Option<String>,
    pub assign_by_default: bool,
    /// Whether the role's members may edit it (otherwise only admins).
    pub member_managed: bool,
    pub description: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub repos: Vec<String>,
    pub skills: Vec<RoleSkillPayload>,
    pub members: Vec<RoleMemberPayload>,
    pub created_by_email: Option<String>,
    #[serde(with = "crate::timestamp::primitive")]
    pub created_at: time::PrimitiveDateTime,
    #[serde(with = "crate::timestamp::primitive")]
    pub updated_at: time::PrimitiveDateTime,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RoleRevisionPayload {
    pub id: i64,
    pub action: String,
    pub detail: Value,
    pub actor_email: Option<String>,
    #[serde(with = "crate::timestamp::primitive")]
    pub created_at: time::PrimitiveDateTime,
}

#[derive(Clone, Debug, Default, sqlx::FromRow)]
struct SettingsRow {
    description: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    repos: Value,
}

fn repos_from(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

// --- writes ----------------------------------------------------------------

/// One linked skill in a role write.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RoleSkillWrite {
    /// The skill's `skl_...` id.
    pub id: String,
    #[serde(default)]
    pub always_apply: bool,
}

/// Body of a role profile create or update. An absent field is left alone; a
/// present `null` (or blank string) clears a setting.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoleProfileWrite {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub harness: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub model: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub reasoning_effort: Option<Option<String>>,
    #[serde(default)]
    pub repos: Option<Vec<String>>,
    #[serde(default)]
    pub skills: Option<Vec<RoleSkillWrite>>,
}

/// Distinguishes an absent field (`None`) from a present `null`
/// (`Some(None)`).
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn clean(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// A repository reference a role may name: `owner/name`.
fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    ok(owner) && ok(name)
}

/// The settings a write leaves the role with, validated.
fn merged_settings(current: &SettingsRow, write: &RoleProfileWrite) -> Result<SettingsRow> {
    let mut errors = FieldErrors::new();
    let mut next = current.clone();
    if let Some(value) = &write.description {
        next.description = clean(value);
        if next
            .description
            .as_deref()
            .is_some_and(|text| text.chars().count() > ROLE_DESCRIPTION_MAX_CHARS)
        {
            errors.add(
                "description",
                format!("is too long (maximum is {ROLE_DESCRIPTION_MAX_CHARS} characters)"),
            );
        }
    }
    if let Some(value) = &write.harness {
        next.harness = clean(value);
        if next
            .harness
            .as_deref()
            .is_some_and(|harness| !ROLE_HARNESS_TYPES.contains(&harness))
        {
            errors.add(
                "harness",
                format!("must be one of {}", ROLE_HARNESS_TYPES.join(", ")),
            );
        }
    }
    if let Some(value) = &write.model {
        next.model = clean(value);
        if next
            .model
            .as_deref()
            .is_some_and(|model| model.chars().count() > ROLE_MODEL_MAX_CHARS)
        {
            errors.add(
                "model",
                format!("is too long (maximum is {ROLE_MODEL_MAX_CHARS} characters)"),
            );
        }
    }
    if let Some(value) = &write.reasoning_effort {
        next.reasoning_effort = clean(value);
        if next
            .reasoning_effort
            .as_deref()
            .is_some_and(|level| !ROLE_REASONING_LEVELS.contains(&level))
        {
            errors.add(
                "reasoning_effort",
                format!("must be one of {}", ROLE_REASONING_LEVELS.join(", ")),
            );
        }
    }
    if let Some(repos) = &write.repos {
        let mut cleaned: Vec<String> = Vec::new();
        for repo in repos {
            let repo = repo.trim();
            if repo.is_empty() || cleaned.iter().any(|existing| existing == repo) {
                continue;
            }
            if !valid_repo(repo) {
                errors.add("repos", format!("{repo:?} must look like owner/name"));
                continue;
            }
            cleaned.push(repo.to_owned());
        }
        if cleaned.len() > ROLE_REPOS_MAX {
            errors.add(
                "repos",
                format!("has too many entries (maximum is {ROLE_REPOS_MAX})"),
            );
        }
        next.repos = json!(cleaned);
    }
    if errors.is_empty() {
        Ok(next)
    } else {
        Err(errors.into())
    }
}

fn validated_name(name: &str) -> Result<String> {
    let name = name.trim();
    let mut errors = FieldErrors::new();
    if name.is_empty() {
        errors.add("name", "can't be blank");
    } else if name.chars().count() > ROLE_NAME_MAX_CHARS {
        errors.add(
            "name",
            format!("is too long (maximum is {ROLE_NAME_MAX_CHARS} characters)"),
        );
    }
    if errors.is_empty() {
        Ok(name.to_owned())
    } else {
        Err(errors.into())
    }
}

async fn settings_row(conn: &mut PgConnection, role_id: i64) -> Result<SettingsRow> {
    Ok(sqlx::query_as(
        "SELECT description, harness, model, reasoning_effort, repos \
         FROM role_settings WHERE role_id = $1",
    )
    .bind(role_id)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or_else(|| SettingsRow {
        repos: json!([]),
        ..SettingsRow::default()
    }))
}

async fn save_settings(
    conn: &mut PgConnection,
    role_id: i64,
    settings: &SettingsRow,
    actor: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO role_settings \
           (role_id, description, harness, model, reasoning_effort, repos, updated_by_id, \
            created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
         ON CONFLICT (role_id) DO UPDATE SET description = EXCLUDED.description, \
           harness = EXCLUDED.harness, model = EXCLUDED.model, \
           reasoning_effort = EXCLUDED.reasoning_effort, repos = EXCLUDED.repos, \
           updated_by_id = EXCLUDED.updated_by_id, updated_at = EXCLUDED.updated_at",
    )
    .bind(role_id)
    .bind(&settings.description)
    .bind(&settings.harness)
    .bind(&settings.model)
    .bind(&settings.reasoning_effort)
    .bind(&settings.repos)
    .bind(actor)
    .bind(timestamp::now())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[derive(Clone, Debug, sqlx::FromRow)]
struct LinkedSkillRow {
    id: i64,
    name: String,
    description: String,
    visibility: String,
    always_apply: bool,
    archived: bool,
    owned: bool,
}

async fn linked_skills(conn: &mut PgConnection, role_id: i64) -> Result<Vec<LinkedSkillRow>> {
    Ok(sqlx::query_as(
        "SELECT skills.id, skills.name, skills.description, skills.visibility, \
                rs.always_apply, skills.archived_at IS NOT NULL AS archived, \
                COALESCE(skills.role_id = rs.role_id, false) AS owned \
         FROM role_skills rs JOIN skills ON skills.id = rs.skill_id \
         WHERE rs.role_id = $1 ORDER BY skills.name ASC, skills.id ASC",
    )
    .bind(role_id)
    .fetch_all(&mut *conn)
    .await?)
}

/// Replaces a role's linked skills. `actor` must be able to read every skill
/// it adds, so a role cannot be used to reach someone else's private skill,
/// and a skill another role owns is never linkable. A skill the role owns
/// that is left out of the list is archived: it exists only as part of the
/// role.
async fn replace_skills(
    conn: &mut PgConnection,
    role_id: i64,
    skills: &[RoleSkillWrite],
    actor: i64,
    actor_is_admin: bool,
) -> Result<()> {
    let mut errors = FieldErrors::new();
    if skills.len() > ROLE_SKILLS_MAX {
        errors.add(
            "skills",
            format!("has too many entries (maximum is {ROLE_SKILLS_MAX})"),
        );
        return Err(errors.into());
    }
    let existing: Vec<i64> =
        sqlx::query_scalar("SELECT skill_id FROM role_skills WHERE role_id = $1")
            .bind(role_id)
            .fetch_all(&mut *conn)
            .await?;
    let mut wanted: Vec<(i64, bool)> = Vec::new();
    let mut always_bytes: usize = 0;
    for skill in skills {
        let Some(id) = model::Skill::decode_oid(skill.id.trim()) else {
            errors.add("skills", format!("{:?} is not a skill id", skill.id));
            continue;
        };
        if wanted.iter().any(|(existing, _)| *existing == id) {
            continue;
        }
        let row: Option<(bool, bool, i32)> = sqlx::query_as(
            "SELECT \
               (skills.role_id IS NULL AND (skills.visibility = 'shared' OR skills.user_id = $2 \
                OR skills.id IN (SELECT skill_id FROM skill_editors WHERE user_id = $2) \
                OR skills.id IN (SELECT skill_id FROM skill_readers WHERE user_id = $2))) \
                 AS readable, \
               (skills.role_id IS NOT NULL AND skills.role_id <> $3) AS foreign_owned, \
               octet_length(skills.content) \
             FROM skills WHERE skills.id = $1 AND skills.archived_at IS NULL",
        )
        .bind(id)
        .bind(actor)
        .bind(role_id)
        .fetch_optional(&mut *conn)
        .await?;
        let already_linked = existing.contains(&id);
        match row {
            None if already_linked => wanted.push((id, skill.always_apply)),
            None => errors.add("skills", format!("{:?} was not found", skill.id)),
            Some((readable, foreign_owned, bytes)) => {
                if foreign_owned || !(readable || actor_is_admin || already_linked) {
                    errors.add("skills", format!("{:?} was not found", skill.id));
                    continue;
                }
                if skill.always_apply {
                    always_bytes += usize::try_from(bytes).unwrap_or(0);
                }
                wanted.push((id, skill.always_apply));
            }
        }
    }
    if always_bytes > ROLE_ALWAYS_APPLY_MAX_BYTES {
        errors.add(
            "skills",
            format!(
                "always-applied skills add up to {always_bytes} bytes \
                 (maximum is {ROLE_ALWAYS_APPLY_MAX_BYTES})"
            ),
        );
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let ids: Vec<i64> = wanted.iter().map(|(id, _)| *id).collect();
    sqlx::query(
        "UPDATE skills SET archived_at = now(), updated_at = now(), \
             lock_version = lock_version + 1 \
         WHERE role_id = $1 AND archived_at IS NULL AND NOT (id = ANY($2))",
    )
    .bind(role_id)
    .bind(&ids)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM role_skills WHERE role_id = $1 AND NOT (skill_id = ANY($2))")
        .bind(role_id)
        .bind(&ids)
        .execute(&mut *conn)
        .await?;
    for (skill_id, always_apply) in wanted {
        sqlx::query(
            "INSERT INTO role_skills (role_id, skill_id, always_apply, created_by_id, created_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (role_id, skill_id) DO UPDATE SET always_apply = EXCLUDED.always_apply",
        )
        .bind(role_id)
        .bind(skill_id)
        .bind(always_apply)
        .bind(actor)
        .bind(timestamp::now())
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

// --- skills a role owns ----------------------------------------------------

/// The fields of a skill a role owns. `lock_version` guards an update against
/// a concurrent edit; a create ignores it.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoleSkillDraft {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub lock_version: Option<i32>,
}

/// A role-owned skill in full, for the edit form.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RoleOwnedSkillPayload {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub lock_version: i32,
    pub updated_at: String,
}

impl From<Skill> for RoleOwnedSkillPayload {
    fn from(skill: Skill) -> Self {
        Self {
            id: skill.oid(),
            name: skill.name,
            description: skill.description,
            instructions: skill.content,
            lock_version: skill.lock_version,
            updated_at: skill.updated_at,
        }
    }
}

fn skill_draft(write: &RoleSkillDraft) -> SkillDraft {
    SkillDraft {
        name: write.name.clone(),
        description: write.description.clone(),
        content: write.instructions.clone(),
        visibility: Some("private".to_owned()),
        listed_in_prompt: Some(false),
        lock_version: write.lock_version,
        lock_version_supplied: write.lock_version.is_some(),
    }
}

fn skill_write_error(error: SkillWriteError) -> PrincipalError {
    let mut errors = FieldErrors::new();
    match error {
        SkillWriteError::Invalid(errors) => return errors.into(),
        SkillWriteError::Missing => return model::Skill::not_found().into(),
        SkillWriteError::Error(error) => return error.into(),
        SkillWriteError::Stale => errors.add_base(
            "This skill was changed by someone else. Reload it and apply your edit again.",
        ),
        SkillWriteError::Conflicts => errors.add("name", "has already been taken"),
    }
    errors.into()
}

/// The active skill `skill_oid` names, when `role_id` owns it.
async fn owned_skill(pool: &PgPool, role_id: i64, skill_oid: &str) -> Result<Skill> {
    let id = model::Skill::decode_oid(skill_oid).ok_or_else(model::Skill::not_found)?;
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM skills \
         WHERE id = $1 AND role_id = $2 AND archived_at IS NULL)",
    )
    .bind(id)
    .bind(role_id)
    .fetch_one(pool)
    .await?;
    if !owned {
        return Err(model::Skill::not_found().into());
    }
    Ok(skill_by_id(pool, id)
        .await?
        .ok_or_else(model::Skill::not_found)?)
}

pub async fn show_role_skill(
    pool: &PgPool,
    role_id: i64,
    skill_oid: &str,
) -> Result<RoleOwnedSkillPayload> {
    Ok(owned_skill(pool, role_id, skill_oid).await?.into())
}

/// Creates a skill that belongs to the role and links it. The skill is
/// private and stays out of the catalog; holding the role is the only way to
/// read or edit it.
pub async fn create_role_skill(
    pool: &PgPool,
    role_id: i64,
    write: &RoleSkillDraft,
    actor: i64,
) -> Result<RoleOwnedSkillPayload> {
    let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM role_skills WHERE role_id = $1")
        .bind(role_id)
        .fetch_one(pool)
        .await?;
    if usize::try_from(linked).unwrap_or(usize::MAX) >= ROLE_SKILLS_MAX {
        let mut errors = FieldErrors::new();
        errors.add_base(format!(
            "This role already has the most skills it can hold ({ROLE_SKILLS_MAX})."
        ));
        return Err(errors.into());
    }
    let skill = create_skill(pool, actor, skill_draft(write), &[], &[])
        .await
        .map_err(skill_write_error)?;
    let attach = async {
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE skills SET role_id = $2 WHERE id = $1")
            .bind(skill.id)
            .bind(role_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO role_skills (role_id, skill_id, always_apply, created_by_id, created_at) \
             VALUES ($1, $2, false, $3, $4)",
        )
        .bind(role_id)
        .bind(skill.id)
        .bind(actor)
        .bind(timestamp::now())
        .execute(&mut *tx)
        .await?;
        record_revision(
            &mut tx,
            role_id,
            Some(actor),
            "skill_created",
            json!({ "skill_id": skill.oid(), "name": skill.name }),
        )
        .await?;
        invalidate::invalidate(&mut tx, Scope::Role(role_id)).await?;
        tx.commit().await?;
        Result::Ok(())
    };
    if let Err(error) = attach.await {
        // Without the role the skill would be a stray private skill of the
        // actor's; take it back out.
        archive_skill(pool, skill.id).await?;
        return Err(error);
    }
    Ok(skill.into())
}

pub async fn update_role_skill(
    pool: &PgPool,
    role_id: i64,
    skill_oid: &str,
    write: &RoleSkillDraft,
    actor: i64,
) -> Result<RoleOwnedSkillPayload> {
    let skill = owned_skill(pool, role_id, skill_oid).await?;
    let updated = update_skill(pool, &skill, skill_draft(write), None, None)
        .await
        .map_err(skill_write_error)?;
    let mut tx = pool.begin().await?;
    record_revision(
        &mut tx,
        role_id,
        Some(actor),
        "skill_updated",
        json!({ "skill_id": updated.oid(), "name": updated.name }),
    )
    .await?;
    invalidate::invalidate(&mut tx, Scope::Role(role_id)).await?;
    tx.commit().await?;
    Ok(updated.into())
}

/// Appends one entry to a role's history.
pub async fn record_revision(
    conn: &mut PgConnection,
    role_id: i64,
    actor: Option<i64>,
    action: &str,
    detail: Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO role_revisions (role_id, actor_user_id, action, detail, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(role_id)
    .bind(actor)
    .bind(action)
    .bind(detail)
    .bind(timestamp::now())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// [`record_revision`] on its own connection, for changes made by the
/// existing grant and role functions.
pub async fn record_revision_on(
    pool: &PgPool,
    role_id: i64,
    actor: Option<i64>,
    action: &str,
    detail: Value,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    record_revision(&mut conn, role_id, actor, action, detail).await
}

/// What a role's history stores for its settings and skills.
async fn snapshot(conn: &mut PgConnection, role_id: i64, name: Option<&str>) -> Result<Value> {
    let settings = settings_row(conn, role_id).await?;
    let skills = linked_skills(conn, role_id).await?;
    Ok(json!({
        "name": name,
        "description": settings.description,
        "harness": settings.harness,
        "model": settings.model,
        "reasoning_effort": settings.reasoning_effort,
        "repos": settings.repos,
        "skills": skills.iter().map(|skill| json!({
            "id": model::Skill::oid(skill.id),
            "name": skill.name,
            "always_apply": skill.always_apply,
        })).collect::<Vec<_>>(),
    }))
}

/// The top-level keys whose values differ between two snapshots.
fn changed_keys(before: &Value, after: &Value) -> Vec<String> {
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Vec::new();
    };
    after
        .iter()
        .filter(|(key, value)| before.get(*key) != Some(value))
        .map(|(key, _)| key.clone())
        .collect()
}

/// Creates a role with its profile and makes `creator`'s own Console
/// principal a member, so the creator keeps access to what they made.
pub async fn create_role_profile(
    pool: &PgPool,
    write: &RoleProfileWrite,
    creator: i64,
    creator_is_admin: bool,
) -> Result<RoleProfilePayload> {
    let name = validated_name(write.name.as_deref().unwrap_or_default())?;
    let settings = merged_settings(
        &SettingsRow {
            repos: json!([]),
            ..SettingsRow::default()
        },
        write,
    )?;
    // Signing in does not create a person's Console principal, so make sure
    // the creator has one to hold the role with.
    let own_principal = user_principal(pool, creator).await?;
    let mut tx = pool.begin().await?;
    let now = timestamp::now();
    let role_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, labels, assign_by_default, created_by_id, created_at, updated_at) \
         VALUES ($1, $4, false, $2, $3, $3) RETURNING id",
    )
    .bind(&name)
    .bind(creator)
    .bind(now)
    .bind(json!({ "managed-by": MEMBER_MANAGED }))
    .fetch_one(&mut *tx)
    .await?;
    save_settings(&mut tx, role_id, &settings, creator).await?;
    if let Some(skills) = &write.skills {
        replace_skills(&mut tx, role_id, skills, creator, creator_is_admin).await?;
    }
    if let Some(principal_id) = own_principal {
        sqlx::query(
            "INSERT INTO principal_roles (principal_id, role_id, created_at, updated_at) \
             VALUES ($1, $2, $3, $3) ON CONFLICT (principal_id, role_id) DO NOTHING",
        )
        .bind(principal_id)
        .bind(role_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        invalidate::invalidate(&mut tx, Scope::Principal(principal_id)).await?;
    }
    let after = snapshot(&mut tx, role_id, Some(&name)).await?;
    record_revision(
        &mut tx,
        role_id,
        Some(creator),
        "created",
        json!({ "after": after }),
    )
    .await?;
    tx.commit().await?;
    show_role_profile(pool, role_id).await
}

/// Applies a profile write to an existing role and records what changed.
pub async fn update_role_profile(
    pool: &PgPool,
    role_id: i64,
    write: &RoleProfileWrite,
    actor: i64,
    actor_is_admin: bool,
) -> Result<RoleProfilePayload> {
    let mut tx = pool.begin().await?;
    let row: RoleRow = model::find_by_id::<model::Role, RoleRow, _>(&mut *tx, role_id)
        .await?
        .ok_or_else(model::Role::not_found)?;
    let before = snapshot(&mut tx, role_id, row.name.as_deref()).await?;
    let mut name = row.name.clone();
    if let Some(next) = &write.name {
        let next = validated_name(next)?;
        if row.name.as_deref() != Some(next.as_str()) {
            sqlx::query("UPDATE roles SET name = $2, updated_at = $3 WHERE id = $1")
                .bind(role_id)
                .bind(&next)
                .bind(timestamp::now())
                .execute(&mut *tx)
                .await?;
        }
        name = Some(next);
    }
    let current = settings_row(&mut tx, role_id).await?;
    let settings = merged_settings(&current, write)?;
    save_settings(&mut tx, role_id, &settings, actor).await?;
    if let Some(skills) = &write.skills {
        replace_skills(&mut tx, role_id, skills, actor, actor_is_admin).await?;
    }
    let after = snapshot(&mut tx, role_id, name.as_deref()).await?;
    let changed = changed_keys(&before, &after);
    if !changed.is_empty() {
        record_revision(
            &mut tx,
            role_id,
            Some(actor),
            "updated",
            json!({ "changed": changed, "before": before, "after": after }),
        )
        .await?;
        // Sessions read the profile when they start, and a principal's cached
        // sync config should not outlive a change to what its role carries.
        invalidate::invalidate(&mut tx, Scope::Role(role_id)).await?;
    }
    tx.commit().await?;
    show_role_profile(pool, role_id).await
}

// --- members ---------------------------------------------------------------

/// Who to add to a role: exactly one of the fields.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoleMemberWrite {
    /// A principal's `prn_...` id.
    #[serde(default)]
    pub principal_id: Option<String>,
    /// A Console user's email; resolves to that user's Console principal.
    #[serde(default)]
    pub email: Option<String>,
    /// A Slack channel id; resolves to that channel's principal.
    #[serde(default)]
    pub slack_channel_id: Option<String>,
}

/// The principals a member write names. A person is one principal; a Slack
/// channel is every principal that names the channel, created in the form the
/// Slack ingress uses when there is none yet.
async fn resolve_member(pool: &PgPool, write: &RoleMemberWrite, actor: i64) -> Result<Vec<i64>> {
    let principal = clean(&write.principal_id);
    let email = clean(&write.email);
    let channel = clean(&write.slack_channel_id);
    let mut errors = FieldErrors::new();
    let given = [principal.is_some(), email.is_some(), channel.is_some()]
        .iter()
        .filter(|given| **given)
        .count();
    if given != 1 {
        errors.add_base("give exactly one of principal_id, email, slack_channel_id");
        return Err(errors.into());
    }
    if let Some(oid) = principal {
        let id = model::Principal::decode_oid(&oid);
        let found: Option<i64> = match id {
            Some(id) => {
                sqlx::query_scalar("SELECT id FROM principals WHERE id = $1")
                    .bind(id)
                    .fetch_optional(pool)
                    .await?
            }
            None => None,
        };
        return found
            .map(|id| vec![id])
            .ok_or_else(|| model::Principal::not_found().into());
    }
    if let Some(email) = email {
        let user_id: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM users WHERE lower(email) = lower($1) AND status = 'active'",
        )
        .bind(&email)
        .fetch_optional(pool)
        .await?;
        let principal = match user_id {
            Some(user_id) => user_principal(pool, user_id).await?,
            None => None,
        };
        return principal.map(|id| vec![id]).ok_or_else(|| {
            errors.add("email", "is not an active Console user");
            errors.into()
        });
    }
    let channel = channel.unwrap_or_default().to_uppercase();
    if !SLACK_CHANNEL_ID.is_match(&channel) {
        errors.add("slack_channel_id", "is not a Slack channel id");
        return Err(errors.into());
    }
    let found = channel_principals(pool, &channel).await?;
    if !found.is_empty() {
        return Ok(found);
    }
    // The agent has not been used in the channel yet. Create its principal the
    // way the runtime names it for a Slack thread key without a workspace
    // (`centaur_iron_control::principal`), so the first message finds the role.
    let foreign_id = format!("slack-channel-{}", channel.to_lowercase());
    let write: PrincipalWrite = serde_json::from_value(json!({
        "foreign_id": foreign_id,
        "name": format!("Slack Channel {channel}"),
        "kind": "slack_channel",
        "slack_channel_id": channel,
    }))
    .map_err(|error| PrincipalError::Internal(error.to_string()))?;
    let (view, _) = upsert_principal(pool, &foreign_id, &write, actor).await?;
    Ok(vec![view.row.id])
}

/// Every principal that names Slack channel `channel`.
async fn channel_principals(pool: &PgPool, channel: &str) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM principals WHERE kind = 'slack_channel' AND slack_channel_id = $1 \
         ORDER BY id",
    )
    .bind(channel)
    .fetch_all(pool)
    .await?)
}

static SLACK_CHANNEL_ID: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^[CG][A-Z0-9]{8,}$").expect("valid regex"));

/// The Console principal of an active user, created if the user does not have
/// one yet. `None` when the user is missing or not active.
async fn user_principal(pool: &PgPool, user_id: i64) -> Result<Option<i64>> {
    let Some(user) = crate::find_console_user(pool, user_id).await? else {
        return Ok(None);
    };
    if user.status != crate::ConsoleUserStatus::Active {
        return Ok(None);
    }
    let principal = crate::areas::auth_pages::provision_user_principal(pool, &user).await?;
    Ok(Some(principal.id))
}

/// Assigns the role to the principal a member write names. Returns whether
/// the assignment is new.
pub async fn add_role_member(
    pool: &PgPool,
    role_id: i64,
    write: &RoleMemberWrite,
    actor: i64,
) -> Result<bool> {
    let principal_ids = resolve_member(pool, write, actor).await?;
    let mut tx = pool.begin().await?;
    let mut added = Vec::new();
    for principal_id in &principal_ids {
        let inserted = sqlx::query(
            "INSERT INTO principal_roles (principal_id, role_id, created_at, updated_at) \
             VALUES ($1, $2, $3, $3) ON CONFLICT (principal_id, role_id) DO NOTHING",
        )
        .bind(principal_id)
        .bind(role_id)
        .bind(timestamp::now())
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if inserted {
            invalidate::invalidate(&mut tx, Scope::Principal(*principal_id)).await?;
            added.push(*principal_id);
        }
    }
    // One history entry per member, however many principals name it.
    if let Some(first) = added.first() {
        let detail = member_detail(&mut tx, *first).await?;
        record_revision(&mut tx, role_id, Some(actor), "member_added", detail).await?;
    }
    tx.commit().await?;
    Ok(!added.is_empty())
}

/// Removes the role from a principal.
pub async fn remove_role_member(
    pool: &PgPool,
    role_id: i64,
    principal_oid: &str,
    actor: i64,
) -> Result<()> {
    let principal_id = model::Principal::decode_oid(principal_oid.trim())
        .ok_or_else(model::Principal::not_found)?;
    let mut tx = pool.begin().await?;
    // Unbinding a channel unbinds every principal that names it.
    let removed: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM principal_roles WHERE role_id = $2 AND principal_id IN ( \
           SELECT $1 UNION SELECT sibling.id FROM principals me \
           JOIN principals sibling ON sibling.kind = 'slack_channel' \
             AND sibling.slack_channel_id = me.slack_channel_id \
           WHERE me.id = $1 AND me.kind = 'slack_channel') \
         RETURNING principal_id",
    )
    .bind(principal_id)
    .bind(role_id)
    .fetch_all(&mut *tx)
    .await?;
    if !removed.contains(&principal_id) {
        return Err(model::PrincipalRole::not_found().into());
    }
    for removed_id in removed {
        invalidate::invalidate(&mut tx, Scope::Principal(removed_id)).await?;
    }
    let detail = member_detail(&mut tx, principal_id).await?;
    record_revision(&mut tx, role_id, Some(actor), "member_removed", detail).await?;
    tx.commit().await?;
    Ok(())
}

async fn member_detail(conn: &mut PgConnection, principal_id: i64) -> Result<Value> {
    let row: Option<(Option<String>, Option<String>, String)> =
        sqlx::query_as("SELECT foreign_id, name, kind FROM principals WHERE id = $1")
            .bind(principal_id)
            .fetch_optional(&mut *conn)
            .await?;
    let (foreign_id, name, kind) = row.unwrap_or((None, None, "unknown".to_owned()));
    Ok(json!({
        "principal_id": model::Principal::oid(principal_id),
        "foreign_id": foreign_id,
        "name": name,
        "kind": kind,
    }))
}

// --- reads -----------------------------------------------------------------

#[derive(Clone, Debug, sqlx::FromRow)]
struct MemberRow {
    id: i64,
    foreign_id: Option<String>,
    name: Option<String>,
    kind: String,
    slack_channel_id: Option<String>,
    slack_channel_name: Option<String>,
    user_email: Option<String>,
}

/// One row per Slack channel: a channel named by several principals is listed
/// once, by the first of them.
fn dedup_channels(members: Vec<MemberRow>) -> Vec<MemberRow> {
    let mut seen = std::collections::HashSet::new();
    members
        .into_iter()
        .filter(
            |member| match (&member.kind[..], &member.slack_channel_id) {
                ("slack_channel", Some(channel)) => seen.insert(channel.clone()),
                _ => true,
            },
        )
        .collect()
}

pub async fn show_role_profile(pool: &PgPool, role_id: i64) -> Result<RoleProfilePayload> {
    let mut conn = pool.acquire().await?;
    let row: RoleRow = model::find_by_id::<model::Role, RoleRow, _>(&mut *conn, role_id)
        .await?
        .ok_or_else(model::Role::not_found)?;
    let settings = settings_row(&mut conn, role_id).await?;
    let skills = linked_skills(&mut conn, role_id).await?;
    let members: Vec<MemberRow> = sqlx::query_as(
        "SELECT p.id, p.foreign_id, p.name, p.kind, p.slack_channel_id, \
           (SELECT c.name FROM slack_bot_channels c \
              WHERE c.channel_id = p.slack_channel_id AND c.private = false \
              ORDER BY c.channel_id LIMIT 1) AS slack_channel_name, \
           COALESCE(u.email, (SELECT iu.email FROM user_identities ui \
              JOIN users iu ON iu.id = ui.user_id \
              WHERE p.kind = 'slack_dm' AND ui.provider = 'slack' \
                AND lower(trim(ui.subject)) = lower(trim(p.slack_user_id)) \
                AND lower(trim(ui.team_id)) = lower(trim(p.slack_team_id)) \
              ORDER BY ui.id LIMIT 1)) AS user_email \
         FROM principal_roles pr JOIN principals p ON p.id = pr.principal_id \
         LEFT JOIN users u ON u.id = p.console_user_id \
         WHERE pr.role_id = $1 ORDER BY pr.id ASC",
    )
    .bind(role_id)
    .fetch_all(&mut *conn)
    .await?;
    let created_by_email: Option<String> =
        sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(row.created_by_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(RoleProfilePayload {
        id: model::Role::oid(row.id),
        foreign_id: row.foreign_id,
        name: row.name,
        assign_by_default: row.assign_by_default,
        member_managed: !row.assign_by_default
            && row.labels.get("managed-by").and_then(Value::as_str) == Some(MEMBER_MANAGED),
        description: settings.description,
        harness: settings.harness,
        model: settings.model,
        reasoning_effort: settings.reasoning_effort,
        repos: repos_from(&settings.repos),
        skills: skills
            .into_iter()
            .map(|skill| RoleSkillPayload {
                id: model::Skill::oid(skill.id),
                name: skill.name,
                description: skill.description,
                visibility: skill.visibility,
                always_apply: skill.always_apply,
                archived: skill.archived,
                owned: skill.owned,
            })
            .collect(),
        members: dedup_channels(members)
            .into_iter()
            .map(|member| RoleMemberPayload {
                principal_id: model::Principal::oid(member.id),
                foreign_id: member.foreign_id,
                name: member.name,
                kind: member.kind,
                slack_channel_id: member.slack_channel_id,
                slack_channel_name: member.slack_channel_name,
                user_email: member.user_email,
            })
            .collect(),
        created_by_email,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// The role ids `user_id` may manage: every role for an admin, otherwise the
/// ones it created or holds, never a default role.
pub async fn manageable_role_ids(pool: &PgPool, user_id: i64, is_admin: bool) -> Result<Vec<i64>> {
    let sql = if is_admin {
        "SELECT roles.id FROM roles WHERE $1::bigint IS NOT NULL \
         ORDER BY roles.name ASC NULLS LAST, roles.id ASC"
            .to_owned()
    } else {
        format!(
            "SELECT roles.id FROM roles WHERE {} ORDER BY roles.name ASC NULLS LAST, roles.id ASC",
            member_editable("$1")
        )
    };
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(user_id)
        .fetch_all(pool)
        .await?)
}

/// A role's history, newest first.
pub async fn role_history(
    pool: &PgPool,
    role_id: i64,
    limit: i64,
) -> Result<Vec<RoleRevisionPayload>> {
    let rows: Vec<(i64, String, Value, Option<String>, time::PrimitiveDateTime)> = sqlx::query_as(
        "SELECT rr.id, rr.action, rr.detail, u.email, rr.created_at \
         FROM role_revisions rr LEFT JOIN users u ON u.id = rr.actor_user_id \
         WHERE rr.role_id = $1 ORDER BY rr.id DESC LIMIT $2",
    )
    .bind(role_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, action, detail, actor_email, created_at)| RoleRevisionPayload {
                id,
                action,
                detail,
                actor_email,
                created_at,
            },
        )
        .collect())
}

// --- grants ----------------------------------------------------------------

/// A secret a non-admin may attach to a role they manage.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AttachableSecretPayload {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub kind: String,
}

/// The static secrets `user_id` created. A non-admin may attach these, and
/// only these, to a role: attaching hands the secret's use to every member.
pub async fn attachable_secrets(
    pool: &PgPool,
    user_id: i64,
) -> Result<Vec<AttachableSecretPayload>> {
    let rows: Vec<(i64, Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT ss.id, ss.name, ss.description, ss.kind FROM static_secrets ss \
         LEFT JOIN broker_credentials bc ON bc.id = ss.broker_credential_id \
         LEFT JOIN oauth_apps oa ON oa.id = bc.oauth_app_id \
         WHERE ss.created_by_id = $1 AND oa.owner_only IS NOT TRUE \
         ORDER BY ss.name ASC NULLS LAST, ss.id ASC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, description, kind)| AttachableSecretPayload {
            id: model::StaticSecret::oid(id),
            name,
            description,
            kind,
        })
        .collect())
}

/// Whether `user_id` created the static secret named by `ssr_...` id.
pub async fn owns_static_secret(pool: &PgPool, secret_oid: &str, user_id: i64) -> Result<bool> {
    let Some(id) = model::StaticSecret::decode_oid(secret_oid.trim()) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM static_secrets WHERE id = $1 AND created_by_id = $2)",
    )
    .bind(id)
    .bind(user_id)
    .fetch_one(pool)
    .await?)
}

// --- session resolution ----------------------------------------------------

/// One skill a role gives a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRoleSkill {
    pub name: String,
    pub description: String,
    /// The skill's text, present when the role always applies it.
    pub content: Option<String>,
}

/// What a principal's roles contribute to a session that runs as it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRoleProfile {
    /// The role the run settings came from, when one sets any.
    pub role_id: Option<String>,
    pub role_name: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub repos: Vec<String>,
    pub skills: Vec<SessionRoleSkill>,
}

impl SessionRoleProfile {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Resolves the role profile for a principal named by `prn_...` id or
/// `foreign_id`.
///
/// Run settings come from one role: the most recently assigned role that the
/// principal holds directly and that sets any, falling back to a default role
/// that does. Skills are the union of every role the principal holds and
/// every default role, so a default role's skills reach principals created
/// before it became a default.
pub async fn session_role_profile(
    pool: &PgPool,
    principal_ident: &str,
) -> Result<SessionRoleProfile> {
    let ident = principal_ident.trim();
    let principal_id: Option<i64> = match model::Principal::decode_oid(ident) {
        Some(id) => Some(id),
        None if ident.is_empty() => None,
        None => {
            sqlx::query_scalar("SELECT id FROM principals WHERE foreign_id = $1")
                .bind(ident)
                .fetch_optional(pool)
                .await?
        }
    };
    let Some(principal_id) = principal_id else {
        return Ok(SessionRoleProfile::default());
    };
    let mut profile = SessionRoleProfile::default();
    #[allow(clippy::type_complexity)]
    let settings: Option<(
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Value,
    )> = sqlx::query_as(
        "SELECT roles.id, roles.name, rs.harness, rs.model, rs.reasoning_effort, rs.repos \
         FROM roles JOIN role_settings rs ON rs.role_id = roles.id \
         LEFT JOIN principal_roles pr ON pr.role_id = roles.id AND pr.principal_id = $1 \
         WHERE (pr.id IS NOT NULL OR roles.assign_by_default) \
           AND (rs.harness IS NOT NULL OR rs.model IS NOT NULL \
                OR rs.reasoning_effort IS NOT NULL OR jsonb_array_length(rs.repos) > 0) \
         ORDER BY roles.assign_by_default ASC, pr.id DESC NULLS LAST, roles.id DESC LIMIT 1",
    )
    .bind(principal_id)
    .fetch_optional(pool)
    .await?;
    if let Some((role_id, name, harness, model_name, reasoning_effort, repos)) = settings {
        profile.role_id = Some(model::Role::oid(role_id));
        profile.role_name = name;
        profile.harness = harness;
        profile.model = model_name;
        profile.reasoning_effort = reasoning_effort;
        profile.repos = repos_from(&repos);
    }
    let skills: Vec<(String, String, bool, String)> = sqlx::query_as(
        "SELECT skills.name, skills.description, bool_or(rs.always_apply), skills.content \
         FROM role_skills rs JOIN skills ON skills.id = rs.skill_id \
         JOIN roles ON roles.id = rs.role_id \
         WHERE skills.archived_at IS NULL AND (roles.assign_by_default OR roles.id IN \
           (SELECT role_id FROM principal_roles WHERE principal_id = $1)) \
         GROUP BY skills.id, skills.name, skills.description, skills.content \
         ORDER BY skills.name ASC, skills.id ASC",
    )
    .bind(principal_id)
    .fetch_all(pool)
    .await?;
    profile.skills = skills
        .into_iter()
        .map(
            |(name, description, always_apply, content)| SessionRoleSkill {
                name,
                description,
                content: always_apply.then_some(content),
            },
        )
        .collect();
    Ok(profile)
}

impl From<PrincipalError> for crate::Error {
    fn from(error: PrincipalError) -> Self {
        match error {
            PrincipalError::Database(error) => Self::Database(error),
            PrincipalError::Encryption(error) => Self::Encryption(error),
            PrincipalError::NotFound(message) => Self::NotFound(message),
            PrincipalError::BadRequest(message) | PrincipalError::Internal(message) => {
                Self::InvalidData(message)
            }
            PrincipalError::Validation(errors) => Self::InvalidData(format!("{errors:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_references_must_be_owner_slash_name() {
        assert!(valid_repo("acme/widgets"));
        assert!(valid_repo("acme/widgets.js"));
        assert!(!valid_repo("widgets"));
        assert!(!valid_repo("acme/widgets/extra"));
        assert!(!valid_repo("acme/wid gets"));
        assert!(!valid_repo("/widgets"));
    }

    #[test]
    fn settings_merge_keeps_absent_fields_and_clears_nulls() {
        let current = SettingsRow {
            description: Some("Reviews pull requests".to_owned()),
            harness: Some("codex".to_owned()),
            model: Some("model-a".to_owned()),
            reasoning_effort: None,
            repos: json!(["acme/widgets"]),
        };
        let write: RoleProfileWrite =
            serde_json::from_value(json!({ "model": null, "reasoning_effort": "high" })).unwrap();
        let merged = merged_settings(&current, &write).unwrap();
        assert_eq!(merged.harness.as_deref(), Some("codex"));
        assert_eq!(merged.model, None);
        assert_eq!(merged.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(merged.repos, json!(["acme/widgets"]));
    }

    #[test]
    fn settings_merge_rejects_unknown_values() {
        let write: RoleProfileWrite = serde_json::from_value(json!({
            "harness": "abacus",
            "reasoning_effort": "extreme",
            "repos": ["not a repo"],
        }))
        .unwrap();
        let error = merged_settings(
            &SettingsRow {
                repos: json!([]),
                ..SettingsRow::default()
            },
            &write,
        )
        .unwrap_err();
        let PrincipalError::Validation(errors) = error else {
            panic!("expected validation errors");
        };
        let attributes: Vec<&str> = errors.entries().map(|(attribute, _)| attribute).collect();
        assert_eq!(attributes, ["harness", "reasoning_effort", "repos"]);
    }

    #[test]
    fn changed_keys_names_only_what_differs() {
        let before = json!({ "name": "a", "model": null, "repos": [] });
        let after = json!({ "name": "a", "model": "m", "repos": [] });
        assert_eq!(changed_keys(&before, &after), ["model"]);
    }
}
