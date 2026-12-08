//! Console area: role profiles. A role's run settings, linked skills,
//! members, grants, and history, managed by the people who hold the role as
//! well as by admins.
//!
//! Every route is open to any active Console user; each handler then checks
//! that the caller may manage the role it names. A role the caller may not
//! manage renders the same 404 as one that does not exist. A role assigned by
//! default is managed by admins only.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use centaur_console_db::{
    ConsoleUser,
    areas::{
        automation::{
            ChannelOption, MAX_CHANNEL_OPTIONS, catalog_error, slack_channel_options,
            slack_policy_for_user,
        },
        principals::{
            GrantWrite, Grantee, console_grant_payload, create_grant, destroy_grant, list_grants,
        },
        role_profiles::{
            RoleMemberWrite, RoleProfileWrite, RoleSkillDraft, add_role_member, attachable_secrets,
            can_edit_role, create_role_profile, create_role_skill, manageable_role_ids,
            owns_static_secret, record_revision_on, remove_role_member, role_history,
            show_role_profile, show_role_skill, update_role_profile, update_role_skill,
        },
    },
    model::{ConsoleModel, Grant as GrantModel, Role as RoleModel},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppState,
    console::{
        guard::GuardedRoutes,
        http::{ConsoleError, created_data, json_data, no_content},
        request::{ConsoleData, ConsoleQuery},
    },
};

/// Routes under `/api/v1/console` (paths relative to that prefix).
pub(crate) fn console(routes: GuardedRoutes) -> GuardedRoutes {
    routes
        .console_user("/role_profiles", get(list_handler).post(create_handler))
        .console_user(
            "/role_profiles/attachable_secrets",
            get(attachable_secrets_handler),
        )
        .console_user(
            "/role_profiles/slack_channel_options",
            get(slack_channel_options_handler),
        )
        .console_user(
            "/role_profiles/{id}",
            get(show_handler).patch(update_handler),
        )
        .console_user(
            "/role_profiles/{id}/members",
            axum::routing::post(add_member_handler),
        )
        .console_user(
            "/role_profiles/{id}/members/{principal_id}",
            delete(remove_member_handler),
        )
        .console_user(
            "/role_profiles/{id}/grants",
            get(grants_handler).post(add_grant_handler),
        )
        .console_user(
            "/role_profiles/{id}/grants/{grant_id}",
            delete(remove_grant_handler),
        )
        .console_user(
            "/role_profiles/{id}/skills",
            axum::routing::post(create_skill_handler),
        )
        .console_user(
            "/role_profiles/{id}/skills/{skill_id}",
            get(show_skill_handler).patch(update_skill_handler),
        )
        .console_user("/role_profiles/{id}/history", get(history_handler))
}

fn pool(state: &AppState) -> Result<sqlx::PgPool, ConsoleError> {
    state.console_session_db().map_err(|_| {
        ConsoleError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the console database is not configured",
        )
    })
}

fn role_not_found() -> ConsoleError {
    ConsoleError::not_found("Role not found")
}

/// The role a path names, when the caller may manage it.
async fn manageable_role(
    pool: &sqlx::PgPool,
    oid: &str,
    user: &ConsoleUser,
) -> Result<i64, ConsoleError> {
    let role_id = RoleModel::decode_oid(oid).ok_or_else(role_not_found)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM roles WHERE id = $1)")
        .bind(role_id)
        .fetch_one(pool)
        .await
        .map_err(ConsoleError::internal)?;
    if !exists {
        return Err(role_not_found());
    }
    if user.admin || can_edit_role(pool, role_id, user.id).await? {
        Ok(role_id)
    } else {
        Err(role_not_found())
    }
}

async fn list_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let mut roles = Vec::new();
    for role_id in manageable_role_ids(&pool, user.id, user.admin).await? {
        roles.push(show_role_profile(&pool, role_id).await?);
    }
    Ok(json_data(roles))
}

async fn create_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    ConsoleData(write): ConsoleData<RoleProfileWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role = create_role_profile(&pool, &write, user.id, user.admin).await?;
    Ok(created_data(role))
}

async fn show_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    Ok(json_data(show_role_profile(&pool, role_id).await?))
}

async fn update_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleProfileWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    let role = update_role_profile(&pool, role_id, &write, user.id, user.admin).await?;
    Ok(json_data(role))
}

// Skills a role owns. They are reached only through the role, so each handler
// needs nothing beyond the caller being able to manage it.

async fn create_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleSkillDraft>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    let skill = create_role_skill(&pool, role_id, &write, user.id).await?;
    Ok(created_data(skill))
}

async fn show_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    Ok(json_data(show_role_skill(&pool, role_id, &skill_id).await?))
}

async fn update_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, skill_id)): Path<(String, String)>,
    ConsoleData(write): ConsoleData<RoleSkillDraft>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    let skill = update_role_skill(&pool, role_id, &skill_id, &write, user.id).await?;
    Ok(json_data(skill))
}

async fn add_member_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleMemberWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    add_role_member(&pool, role_id, &write, user.id).await?;
    Ok(created_data(show_role_profile(&pool, role_id).await?))
}

async fn remove_member_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, principal_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    remove_role_member(&pool, role_id, &principal_id, user.id).await?;
    Ok(no_content())
}

async fn grants_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    let mut payloads = Vec::new();
    for row in list_grants(&pool, Grantee::Role(role_id)).await? {
        payloads.push(console_grant_payload(&pool, &row).await?);
    }
    Ok(json_data(payloads))
}

async fn attachable_secrets_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    Ok(json_data(attachable_secrets(&pool, user.id).await?))
}

#[derive(Debug, Default, Deserialize)]
struct ChannelOptionsQuery {
    #[serde(default)]
    q: Option<String>,
}

#[derive(Serialize)]
struct ChannelOptionsPayload {
    data: Vec<ChannelOption>,
    meta: ChannelOptionsMeta,
}

#[derive(Serialize)]
struct ChannelOptionsMeta {
    catalog_error: Option<String>,
}

/// Channel search for the member picker. It shows what the caller could see
/// in Slack: public channels, plus private channels the caller's linked Slack
/// account shares with the bot. A channel outside that set can still be added
/// by id.
async fn slack_channel_options_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    ConsoleQuery(query): ConsoleQuery<ChannelOptionsQuery>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let policy = slack_policy_for_user(&pool, user.id).await?;
    let data =
        slack_channel_options(&pool, &policy, query.q.as_deref(), MAX_CHANNEL_OPTIONS).await?;
    let catalog_error = catalog_error(&pool, &policy).await?;
    let mut response = axum::Json(ChannelOptionsPayload {
        data,
        meta: ChannelOptionsMeta { catalog_error },
    })
    .into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Body of `POST /role_profiles/{id}/grants`: the secret to attach. The
/// grantee is always the role in the path.
#[derive(Deserialize)]
struct RoleGrantBody {
    /// A static secret's `ssr_...` id.
    static_secret_id: String,
}

async fn add_grant_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(body): ConsoleData<RoleGrantBody>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    // Attaching a secret to a role gives its use to every member, so a
    // non-admin may attach only a secret of their own.
    if !user.admin && !owns_static_secret(&pool, &body.static_secret_id, user.id).await? {
        return Err(ConsoleError::not_found("StaticSecret not found"));
    }
    let write = GrantWrite {
        role_id: Some(RoleModel::oid(role_id)),
        static_secret_id: Some(body.static_secret_id.clone()),
        ..GrantWrite::default()
    };
    let (row, created) = create_grant(&pool, &write, user.id).await?;
    let payload = console_grant_payload(&pool, &row).await?;
    if created {
        record_revision_on(
            &pool,
            role_id,
            Some(user.id),
            "grant_added",
            json!({ "grant_id": GrantModel::oid(row.id), "secret": payload.grantable }),
        )
        .await?;
    }
    Ok(created_data(payload))
}

async fn remove_grant_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, grant_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    let grant_not_found = || ConsoleError::not_found("Grant not found");
    let grant_row_id = GrantModel::decode_oid(&grant_id).ok_or_else(grant_not_found)?;
    // The grant has to belong to the role in the path, or a member of one
    // role could remove another role's grants.
    let row = list_grants(&pool, Grantee::Role(role_id))
        .await?
        .into_iter()
        .find(|row| row.id == grant_row_id)
        .ok_or_else(grant_not_found)?;
    let payload = console_grant_payload(&pool, &row).await?;
    destroy_grant(&pool, &grant_id).await?;
    record_revision_on(
        &pool,
        role_id,
        Some(user.id),
        "grant_removed",
        json!({ "grant_id": grant_id, "secret": payload.grantable }),
    )
    .await?;
    Ok(no_content())
}

async fn history_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = manageable_role(&pool, &id, &user).await?;
    Ok(json_data(role_history(&pool, role_id, 200).await?))
}
