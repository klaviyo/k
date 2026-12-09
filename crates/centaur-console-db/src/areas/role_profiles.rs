//! Role settings, skills, runtime bindings, and Console change history.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool, Postgres, Transaction};

use crate::FieldErrors;
use crate::areas::automation::{
    Skill, SkillDraft, SkillWriteError, archive_skill, create_skill, skill_by_id, update_skill,
};
use crate::areas::principals::{
    PrincipalError, PrincipalWrite, ROLE_COLUMNS, Result, RoleRow, present, upsert_principal,
};
use crate::areas::teams::{RoleTeamSummary, team_summary};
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

/// Principals that represent a shared surface.
pub(super) const SURFACE_KINDS: &[&str] = &[
    "slack_channel",
    "discord_channel",
    "teams_conversation",
    "linear_issue",
];

const VISIBLE_ROLES: &str = "($1::bigint IS NULL OR EXISTS (\
    SELECT 1 FROM team_members m WHERE m.team_id = roles.team_id AND m.user_id = $1\
))";

/// A missing viewer id means the caller has Console admin access.
pub async fn visible_role_ids(pool: &PgPool, viewer_id: Option<i64>) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM roles WHERE {VISIBLE_ROLES} \
         ORDER BY name NULLS LAST, id"
    )))
    .bind(viewer_id)
    .fetch_all(pool)
    .await?)
}

pub async fn role_is_visible<'e>(
    executor: impl PgExecutor<'e>,
    role_id: i64,
    viewer_id: Option<i64>,
) -> Result<bool> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM roles WHERE {VISIBLE_ROLES} AND id = $2)"
    )))
    .bind(viewer_id)
    .bind(role_id)
    .fetch_one(executor)
    .await?)
}

/// Opens the snapshot used to authorize and read a role's subresources.
pub async fn read_role(
    pool: &PgPool,
    role_id: i64,
    viewer_id: Option<i64>,
) -> Result<Transaction<'static, Postgres>> {
    let mut tx = role_snapshot(pool).await?;
    if !role_is_visible(&mut *tx, role_id, viewer_id).await? {
        return Err(model::Role::not_found().into());
    }
    Ok(tx)
}

async fn role_snapshot(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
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
pub struct RoleBindingPayload {
    pub principal_id: String,
    pub foreign_id: Option<String>,
    pub name: Option<String>,
    pub kind: String,
    pub slack_channel_id: Option<String>,
    /// The channel's name, when it is a public channel the bot knows.
    pub slack_channel_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RoleProfilePayload {
    pub id: String,
    pub foreign_id: Option<String>,
    pub name: Option<String>,
    pub assign_by_default: bool,
    pub team: Option<RoleTeamSummary>,
    pub description: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub repos: Vec<String>,
    pub skills: Vec<RoleSkillPayload>,
    pub bindings: Vec<RoleBindingPayload>,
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

#[derive(Clone, Debug, Default, PartialEq, sqlx::FromRow)]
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
    pub team_id: Option<Option<String>>,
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

/// Replaces a role's linked skills. A skill owned by another role cannot be
/// linked. A skill this role owns is archived when removed from the list.
async fn replace_skills(
    conn: &mut PgConnection,
    role_id: i64,
    skills: &[RoleSkillWrite],
    actor: i64,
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
        let row: Option<(bool, i32)> = sqlx::query_as(
            "SELECT (role_id IS NOT NULL AND role_id <> $2), octet_length(content) \
             FROM skills WHERE id = $1 AND archived_at IS NULL",
        )
        .bind(id)
        .bind(role_id)
        .fetch_optional(&mut *conn)
        .await?;
        let already_linked = existing.contains(&id);
        match row {
            None if already_linked => wanted.push((id, skill.always_apply)),
            None => errors.add("skills", format!("{:?} was not found", skill.id)),
            Some((foreign_owned, bytes)) => {
                if foreign_owned {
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
async fn owned_skill(conn: &mut PgConnection, role_id: i64, skill_oid: &str) -> Result<Skill> {
    let id = model::Skill::decode_oid(skill_oid).ok_or_else(model::Skill::not_found)?;
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM skills \
         WHERE id = $1 AND role_id = $2 AND archived_at IS NULL)",
    )
    .bind(id)
    .bind(role_id)
    .fetch_one(&mut *conn)
    .await?;
    if !owned {
        return Err(model::Skill::not_found().into());
    }
    Ok(skill_by_id(conn, id)
        .await?
        .ok_or_else(model::Skill::not_found)?)
}

pub async fn show_role_skill(
    conn: &mut PgConnection,
    role_id: i64,
    skill_oid: &str,
) -> Result<RoleOwnedSkillPayload> {
    Ok(owned_skill(conn, role_id, skill_oid).await?.into())
}

/// Creates a skill that belongs to the role and links it. The skill is
/// private and stays out of the catalog.
pub async fn create_role_skill(
    pool: &PgPool,
    role_id: i64,
    write: &RoleSkillDraft,
    actor: i64,
) -> Result<RoleOwnedSkillPayload> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM roles WHERE id = $1)")
        .bind(role_id)
        .fetch_one(pool)
        .await?;
    if !exists {
        return Err(model::Role::not_found().into());
    }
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
        lock_role(&mut tx, role_id).await?;
        let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM role_skills WHERE role_id = $1")
            .bind(role_id)
            .fetch_one(&mut *tx)
            .await?;
        if usize::try_from(linked).unwrap_or(usize::MAX) >= ROLE_SKILLS_MAX {
            let mut errors = FieldErrors::new();
            errors.add_base(format!(
                "This role already has the most skills it can hold ({ROLE_SKILLS_MAX})."
            ));
            return Err(errors.into());
        }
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
        sqlx::query("UPDATE roles SET updated_at = $2 WHERE id = $1")
            .bind(role_id)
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
    let skill = {
        let mut conn = pool.acquire().await?;
        owned_skill(&mut conn, role_id, skill_oid).await?
    };
    let updated = update_skill(pool, &skill, skill_draft(write), None, None)
        .await
        .map_err(skill_write_error)?;
    let mut tx = pool.begin().await?;
    lock_role(&mut tx, role_id).await?;
    sqlx::query("UPDATE roles SET updated_at = $2 WHERE id = $1")
        .bind(role_id)
        .bind(timestamp::now())
        .execute(&mut *tx)
        .await?;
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
async fn snapshot(
    conn: &mut PgConnection,
    role_id: i64,
    name: Option<&str>,
    team_id: Option<i64>,
) -> Result<Value> {
    let settings = settings_row(conn, role_id).await?;
    let skills = linked_skills(conn, role_id).await?;
    Ok(json!({
        "name": name,
        "team_id": team_id.map(model::Team::oid),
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

async fn resolve_team(conn: &mut PgConnection, oid: &str) -> Result<i64> {
    let id = model::Team::decode_oid(oid.trim());
    sqlx::query_scalar("SELECT id FROM teams WHERE id = $1 FOR KEY SHARE")
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| {
            let mut errors = FieldErrors::new();
            errors.add("team_id", "does not identify an existing team");
            errors.into()
        })
}

/// Creates a role without assigning it to any runtime principal.
pub async fn create_role_profile(
    pool: &PgPool,
    write: &RoleProfileWrite,
    creator: i64,
) -> Result<RoleProfilePayload> {
    let name = validated_name(write.name.as_deref().unwrap_or_default())?;
    let settings = merged_settings(
        &SettingsRow {
            repos: json!([]),
            ..SettingsRow::default()
        },
        write,
    )?;
    let mut tx = pool.begin().await?;
    let team_id = match &write.team_id {
        Some(Some(oid)) => Some(resolve_team(&mut tx, oid).await?),
        _ => None,
    };
    let now = timestamp::now();
    let role_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, team_id, created_by_id, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $4) RETURNING id",
    )
    .bind(&name)
    .bind(team_id)
    .bind(creator)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    save_settings(&mut tx, role_id, &settings, creator).await?;
    if let Some(skills) = &write.skills {
        replace_skills(&mut tx, role_id, skills, creator).await?;
    }
    let after = snapshot(&mut tx, role_id, Some(&name), team_id).await?;
    record_revision(
        &mut tx,
        role_id,
        Some(creator),
        "created",
        json!({ "after": after }),
    )
    .await?;
    tx.commit().await?;
    show_role_profile(pool, role_id, None).await
}

/// Applies a profile write to an existing role and records what changed.
pub async fn update_role_profile(
    pool: &PgPool,
    role_id: i64,
    write: &RoleProfileWrite,
    actor: i64,
) -> Result<RoleProfilePayload> {
    let mut tx = pool.begin().await?;
    let row: RoleRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROLE_COLUMNS} FROM roles WHERE id = $1 FOR UPDATE"
    )))
    .bind(role_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(model::Role::not_found)?;
    let before = snapshot(&mut tx, role_id, row.name.as_deref(), row.team_id).await?;
    let name = match &write.name {
        Some(name) => Some(validated_name(name)?),
        None => row.name,
    };
    let team_id = match &write.team_id {
        Some(Some(oid)) => Some(resolve_team(&mut tx, oid).await?),
        Some(None) => None,
        None => row.team_id,
    };
    if team_id.is_some() && row.assign_by_default {
        let mut errors = FieldErrors::new();
        errors.add("team_id", "a default role cannot be assigned to a team");
        return Err(errors.into());
    }
    let current = settings_row(&mut tx, role_id).await?;
    let settings = merged_settings(&current, write)?;
    if settings != current {
        save_settings(&mut tx, role_id, &settings, actor).await?;
    }
    if let Some(skills) = &write.skills {
        replace_skills(&mut tx, role_id, skills, actor).await?;
    }
    let after = snapshot(&mut tx, role_id, name.as_deref(), team_id).await?;
    let changed = changed_keys(&before, &after);
    if !changed.is_empty() {
        sqlx::query("UPDATE roles SET name = $2, team_id = $3, updated_at = $4 WHERE id = $1")
            .bind(role_id)
            .bind(&name)
            .bind(team_id)
            .bind(timestamp::now())
            .execute(&mut *tx)
            .await?;
        record_revision(
            &mut tx,
            role_id,
            Some(actor),
            "updated",
            json!({ "changed": changed, "before": before, "after": after }),
        )
        .await?;
        if changed.iter().any(|key| key != "team_id") {
            invalidate::invalidate(&mut tx, Scope::Role(role_id)).await?;
        }
    }
    tx.commit().await?;
    show_role_profile(pool, role_id, None).await
}

// --- runtime bindings ------------------------------------------------------

/// The surface to bind. Exactly one reference is required.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoleBindingWrite {
    pub principal_id: Option<String>,
    pub slack_channel_id: Option<String>,
}

enum BindingTarget {
    Principal(Option<i64>),
    SlackChannel(String),
}

fn parse_binding(write: &RoleBindingWrite) -> Result<BindingTarget> {
    let principal = clean(&write.principal_id);
    let channel = clean(&write.slack_channel_id);
    let mut errors = FieldErrors::new();
    if principal.is_some() == channel.is_some() {
        errors.add_base("give exactly one of principal_id, slack_channel_id");
        return Err(errors.into());
    }
    if let Some(oid) = principal {
        return Ok(BindingTarget::Principal(model::Principal::decode_oid(&oid)));
    }
    let channel = channel.unwrap_or_default().to_uppercase();
    if !SLACK_CHANNEL_ID.is_match(&channel) {
        errors.add("slack_channel_id", "is not a Slack channel id");
        return Err(errors.into());
    }
    Ok(BindingTarget::SlackChannel(channel))
}

/// Every principal that names Slack channel `channel`.
async fn channel_principals<'e>(
    executor: impl PgExecutor<'e>,
    channel: &str,
    for_update: bool,
) -> Result<Vec<i64>> {
    let suffix = if for_update { " FOR NO KEY UPDATE" } else { "" };
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM principals WHERE kind = 'slack_channel' AND slack_channel_id = $1 \
         ORDER BY id{suffix}"
    )))
    .bind(channel)
    .fetch_all(executor)
    .await?)
}

static SLACK_CHANNEL_ID: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^[CG][A-Z0-9]{8,}$").expect("valid regex"));

/// Binds a runtime surface to a role. A Slack channel binds every principal
/// that names it, creating the ingress principal when none exists yet. Returns
/// whether any new assignment was added.
pub async fn add_role_binding(
    pool: &PgPool,
    role_id: i64,
    write: &RoleBindingWrite,
    actor: i64,
) -> Result<bool> {
    let target = parse_binding(write)?;
    if let BindingTarget::SlackChannel(ref channel) = target
        && channel_principals(pool, channel, false).await?.is_empty()
    {
        // Check that the role exists before creating a channel principal.
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM roles WHERE id = $1)")
            .bind(role_id)
            .fetch_one(pool)
            .await?;
        if !exists {
            return Err(model::Role::not_found().into());
        }
        // The agent has not been used in the channel yet. Create its principal
        // the way the runtime names it for a Slack thread key without a
        // workspace (`centaur_iron_control::principal`), so the first message
        // finds the role.
        let foreign_id = format!("slack-channel-{}", channel.to_lowercase());
        let write: PrincipalWrite = serde_json::from_value(json!({
            "foreign_id": foreign_id,
            "name": format!("Slack Channel {channel}"),
            "kind": "slack_channel",
            "slack_channel_id": channel,
        }))
        .map_err(|error| PrincipalError::Internal(error.to_string()))?;
        upsert_principal(pool, &foreign_id, &write, actor).await?;
    }
    let mut tx = pool.begin().await?;
    lock_role(&mut tx, role_id).await?;
    let principal_ids = match target {
        BindingTarget::Principal(id) => {
            let found: i64 = sqlx::query_scalar(
                "SELECT id FROM principals WHERE id = $1 AND kind = ANY($2) FOR NO KEY UPDATE",
            )
            .bind(id)
            .bind(SURFACE_KINDS)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(model::Principal::not_found)?;
            vec![found]
        }
        BindingTarget::SlackChannel(ref channel) => {
            let found = channel_principals(&mut *tx, channel, true).await?;
            if found.is_empty() {
                return Err(model::Principal::not_found().into());
            }
            found
        }
    };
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
    // One history entry per binding, however many principals name a channel.
    if let Some(first) = added.first() {
        let detail = binding_detail(&mut tx, *first).await?;
        record_revision(&mut tx, role_id, Some(actor), "binding_added", detail).await?;
    }
    tx.commit().await?;
    Ok(!added.is_empty())
}

/// Removes the role from a surface principal (and every sibling principal
/// naming the same Slack channel).
pub async fn remove_role_binding(
    pool: &PgPool,
    role_id: i64,
    principal_oid: &str,
    actor: i64,
) -> Result<()> {
    let principal_id = model::Principal::decode_oid(principal_oid.trim())
        .ok_or_else(model::Principal::not_found)?;
    let mut tx = pool.begin().await?;
    lock_role(&mut tx, role_id).await?;
    // Unbinding a channel unbinds every principal that names it.
    let mut removed: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM principal_roles pr USING principals p \
         WHERE pr.principal_id = p.id AND pr.role_id = $2 AND p.kind = ANY($3) \
           AND p.id IN ( \
             SELECT $1 UNION SELECT sibling.id FROM principals me \
             JOIN principals sibling ON sibling.kind = 'slack_channel' \
               AND sibling.slack_channel_id = me.slack_channel_id \
             WHERE me.id = $1 AND me.kind = 'slack_channel' \
               AND NULLIF(trim(me.slack_channel_id), '') IS NOT NULL) \
         RETURNING pr.principal_id",
    )
    .bind(principal_id)
    .bind(role_id)
    .bind(SURFACE_KINDS)
    .fetch_all(&mut *tx)
    .await?;
    if !removed.contains(&principal_id) {
        return Err(model::PrincipalRole::not_found().into());
    }
    removed.sort_unstable();
    for removed_id in removed {
        invalidate::invalidate(&mut tx, Scope::Principal(removed_id)).await?;
    }
    let detail = binding_detail(&mut tx, principal_id).await?;
    record_revision(&mut tx, role_id, Some(actor), "binding_removed", detail).await?;
    tx.commit().await?;
    Ok(())
}

async fn lock_role(conn: &mut PgConnection, role_id: i64) -> Result<()> {
    sqlx::query_scalar::<_, i64>("SELECT id FROM roles WHERE id = $1 FOR KEY SHARE")
        .bind(role_id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(model::Role::not_found)?;
    Ok(())
}

async fn binding_detail(conn: &mut PgConnection, principal_id: i64) -> Result<Value> {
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
struct BindingRow {
    id: i64,
    foreign_id: Option<String>,
    name: Option<String>,
    kind: String,
    slack_channel_id: Option<String>,
    slack_channel_name: Option<String>,
}

/// One row per Slack channel: a channel named by several principals is listed
/// once, by the first of them.
fn dedup_channels(bindings: Vec<BindingRow>) -> Vec<BindingRow> {
    let mut seen = std::collections::HashSet::new();
    bindings
        .into_iter()
        .filter(
            |binding| match (binding.kind.as_str(), &binding.slack_channel_id) {
                ("slack_channel", Some(channel)) if !channel.trim().is_empty() => {
                    seen.insert(channel.clone())
                }
                _ => true,
            },
        )
        .collect()
}

pub async fn show_role_profile(
    pool: &PgPool,
    role_id: i64,
    viewer_id: Option<i64>,
) -> Result<RoleProfilePayload> {
    let mut conn = role_snapshot(pool).await?;
    let row: RoleRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROLE_COLUMNS} FROM roles WHERE {VISIBLE_ROLES} AND id = $2"
    )))
    .bind(viewer_id)
    .bind(role_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(model::Role::not_found)?;
    let team = team_summary(&mut *conn, row.team_id).await?;
    let settings = settings_row(&mut conn, role_id).await?;
    let skills = linked_skills(&mut conn, role_id).await?;
    let bindings: Vec<BindingRow> = sqlx::query_as(
        "SELECT p.id, p.foreign_id, p.name, p.kind, p.slack_channel_id, \
           (SELECT c.name FROM slack_bot_channels c \
              WHERE c.channel_id = p.slack_channel_id AND c.private = false \
              ORDER BY c.channel_id LIMIT 1) AS slack_channel_name \
         FROM principal_roles pr JOIN principals p ON p.id = pr.principal_id \
         WHERE pr.role_id = $1 AND p.kind = ANY($2) ORDER BY pr.id",
    )
    .bind(role_id)
    .bind(SURFACE_KINDS)
    .fetch_all(&mut *conn)
    .await?;
    let created_by_email: Option<String> =
        sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(row.created_by_id)
            .fetch_optional(&mut *conn)
            .await?;
    conn.commit().await?;
    Ok(RoleProfilePayload {
        id: model::Role::oid(row.id),
        foreign_id: row.foreign_id,
        name: row.name,
        assign_by_default: row.assign_by_default,
        team,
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
        bindings: dedup_channels(bindings)
            .into_iter()
            .map(|binding| RoleBindingPayload {
                principal_id: model::Principal::oid(binding.id),
                foreign_id: binding.foreign_id,
                name: binding.name,
                kind: binding.kind,
                slack_channel_id: binding.slack_channel_id,
                slack_channel_name: binding.slack_channel_name,
            })
            .collect(),
        created_by_email,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// A role's history, newest first.
pub async fn role_history<'e>(
    executor: impl PgExecutor<'e>,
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
    .fetch_all(executor)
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

/// A non-broker static secret available to attach to a role.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AttachableSecretPayload {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub kind: String,
}

pub async fn attachable_secrets(pool: &PgPool) -> Result<Vec<AttachableSecretPayload>> {
    let rows: Vec<(i64, Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT ss.id, ss.name, ss.description, ss.kind FROM static_secrets ss \
         WHERE ss.broker_credential_id IS NULL ORDER BY ss.name NULLS LAST, ss.id",
    )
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
