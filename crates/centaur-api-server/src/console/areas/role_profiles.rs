//! Console role profiles, runtime bindings, secret grants, and history.

use axum::{
    extract::{Path, State},
    http::Method,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use centaur_console_db::{
    ConsoleUser,
    areas::{
        automation::{
            ChannelOption, MAX_CHANNEL_OPTIONS, catalog_error, slack_channel_options,
            slack_policy_for_user,
        },
        principals::{
            GrantWrite, Grantee, console_grant_payload, console_grant_payload_in, create_grant,
            delete_role_with_actor, destroy_grant, list_grants,
        },
        role_profiles::{
            RoleBindingWrite, RoleProfileWrite, RoleSkillDraft, add_role_binding,
            attachable_secrets, create_role_profile, create_role_skill, link_role_skill, read_role,
            record_revision_on, remove_role_binding, remove_role_skill, role_history,
            role_is_visible, show_role_profile, show_role_skill, update_role_profile,
            update_role_skill, visible_role_ids,
        },
    },
    model::{ConsoleModel, Grant as GrantModel, Role as RoleModel},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::pool;
use crate::{
    AppState,
    auth::Capability::{ConsoleAdmin, ConsoleUser as ConsoleUserAccess},
    console::{
        guard::GuardedRoutes,
        http::{ConsoleError, created_data, json_data, no_content},
        request::{ConsoleData, ConsoleQuery},
    },
};

/// Routes under `/api/v1/console` (paths relative to that prefix).
pub(crate) fn console(routes: GuardedRoutes) -> GuardedRoutes {
    routes
        .methods(
            "/role_profiles",
            get(list_handler).post(create_handler),
            [
                (Method::GET, ConsoleUserAccess),
                (Method::HEAD, ConsoleUserAccess),
                (Method::POST, ConsoleAdmin),
            ],
        )
        .console_admin(
            "/role_profiles/attachable_secrets",
            get(attachable_secrets_handler),
        )
        .console_admin(
            "/role_profiles/slack_channel_options",
            get(slack_channel_options_handler),
        )
        .methods(
            "/role_profiles/{id}",
            get(show_handler)
                .patch(update_handler)
                .delete(delete_handler),
            [
                (Method::GET, ConsoleUserAccess),
                (Method::HEAD, ConsoleUserAccess),
                (Method::PATCH, ConsoleAdmin),
                (Method::DELETE, ConsoleAdmin),
            ],
        )
        .console_admin("/role_profiles/{id}/bindings", post(add_binding_handler))
        .console_admin(
            "/role_profiles/{id}/bindings/{principal_id}",
            delete(remove_binding_handler),
        )
        .methods(
            "/role_profiles/{id}/grants",
            get(grants_handler).post(add_grant_handler),
            [
                (Method::GET, ConsoleUserAccess),
                (Method::HEAD, ConsoleUserAccess),
                (Method::POST, ConsoleAdmin),
            ],
        )
        .console_admin(
            "/role_profiles/{id}/grants/{grant_id}",
            delete(remove_grant_handler),
        )
        .console_admin("/role_profiles/{id}/skills", post(create_skill_handler))
        .console_admin("/role_profiles/{id}/skills/link", post(link_skill_handler))
        .methods(
            "/role_profiles/{id}/skills/{skill_id}",
            get(show_skill_handler)
                .patch(update_skill_handler)
                .delete(remove_skill_handler),
            [
                (Method::GET, ConsoleUserAccess),
                (Method::HEAD, ConsoleUserAccess),
                (Method::PATCH, ConsoleAdmin),
                (Method::DELETE, ConsoleAdmin),
            ],
        )
        .console_user("/role_profiles/{id}/history", get(history_handler))
}

fn decode_role_id(oid: &str) -> Result<i64, ConsoleError> {
    Ok(RoleModel::decode_oid(oid).ok_or_else(RoleModel::not_found)?)
}

fn viewer(user: &ConsoleUser) -> Option<i64> {
    (!user.admin).then_some(user.id)
}

async fn existing_role(pool: &sqlx::PgPool, oid: &str) -> Result<i64, ConsoleError> {
    let role_id = decode_role_id(oid)?;
    if !role_is_visible(pool, role_id, None).await? {
        return Err(RoleModel::not_found().into());
    }
    Ok(role_id)
}

async fn list_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let mut roles = Vec::new();
    let viewer_id = viewer(&user);
    for role_id in visible_role_ids(&pool, viewer_id).await? {
        match show_role_profile(&pool, role_id, viewer_id).await {
            Ok(role) => roles.push(role),
            Err(centaur_console_db::areas::principals::PrincipalError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(json_data(roles))
}

async fn create_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    ConsoleData(write): ConsoleData<RoleProfileWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role = create_role_profile(&pool, &write, user.id).await?;
    Ok(created_data(role))
}

async fn show_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    Ok(json_data(
        show_role_profile(&pool, decode_role_id(&id)?, viewer(&user)).await?,
    ))
}

async fn update_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleProfileWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    let role = update_role_profile(&pool, role_id, &write, user.id).await?;
    Ok(json_data(role))
}

async fn delete_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    delete_role_with_actor(&pool(&state)?, decode_role_id(&id)?, Some(user.id)).await?;
    Ok(no_content())
}

async fn create_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleSkillDraft>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    let skill = create_role_skill(&pool, role_id, &write, user.id).await?;
    Ok(created_data(skill))
}

async fn show_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    let mut tx = read_role(&pool, role_id, viewer(&user)).await?;
    let skill = show_role_skill(&mut tx, role_id, &skill_id).await?;
    tx.commit().await?;
    Ok(json_data(skill))
}

#[derive(Deserialize)]
struct RoleSkillLinkBody {
    /// A shared catalog skill's `skl_...` id.
    skill_id: String,
}

async fn link_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(body): ConsoleData<RoleSkillLinkBody>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    link_role_skill(&pool, role_id, &body.skill_id, user.id).await?;
    Ok(created_data(show_role_profile(&pool, role_id, None).await?))
}

async fn update_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, skill_id)): Path<(String, String)>,
    ConsoleData(write): ConsoleData<RoleSkillDraft>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    let skill = update_role_skill(&pool, role_id, &skill_id, &write, user.id).await?;
    Ok(json_data(skill))
}

async fn remove_skill_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    remove_role_skill(&pool, role_id, &skill_id, user.id).await?;
    Ok(no_content())
}

async fn add_binding_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
    ConsoleData(write): ConsoleData<RoleBindingWrite>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    add_role_binding(&pool, role_id, &write, user.id).await?;
    Ok(created_data(show_role_profile(&pool, role_id, None).await?))
}

async fn remove_binding_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path((id, principal_id)): Path<(String, String)>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    remove_role_binding(&pool, role_id, &principal_id, user.id).await?;
    Ok(no_content())
}

async fn grants_handler(
    State(state): State<AppState>,
    user: ConsoleUser,
    Path(id): Path<String>,
) -> Result<Response, ConsoleError> {
    let pool = pool(&state)?;
    let role_id = decode_role_id(&id)?;
    let mut tx = read_role(&pool, role_id, viewer(&user)).await?;
    let mut payloads = Vec::new();
    for row in list_grants(&mut *tx, Grantee::Role(role_id)).await? {
        payloads.push(console_grant_payload_in(&mut tx, &row).await?);
    }
    tx.commit().await?;
    Ok(json_data(payloads))
}

async fn attachable_secrets_handler(
    State(state): State<AppState>,
) -> Result<Response, ConsoleError> {
    Ok(json_data(attachable_secrets(&pool(&state)?).await?))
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

/// Channel search for the binding picker. It shows what the caller could see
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
    let role_id = existing_role(&pool, &id).await?;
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
    let role_id = existing_role(&pool, &id).await?;
    let grant_not_found = || ConsoleError::not_found("Grant not found");
    let grant_row_id = GrantModel::decode_oid(&grant_id).ok_or_else(grant_not_found)?;
    // The grant has to belong to the role in the path.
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
    let role_id = decode_role_id(&id)?;
    let mut tx = read_role(&pool, role_id, viewer(&user)).await?;
    let history = role_history(&mut *tx, role_id, 200).await?;
    tx.commit().await?;
    Ok(json_data(history))
}
