//! A default role's secret changes reach every principal's cached proxy
//! config. Kept in its own test binary: making a role the default bumps every
//! principal, which would disturb exact cache-version counts in other tests.

use sqlx::PgPool;

mod common;

use common::database;

async fn version(pool: &PgPool, principal_id: i64) -> i64 {
    sqlx::query_scalar("SELECT sync_config_cache_version FROM principals WHERE id = $1")
        .bind(principal_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn secret_source_and_request_rule_changes_reach_default_role_holders() {
    let Some(pool) = database().await else {
        return;
    };
    let unique = format!("{:032x}", rand::random::<u128>());
    let admin: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, admin, status, created_at, updated_at) \
         VALUES ($1, true, 'active', now(), now()) RETURNING id",
    )
    .bind(format!("admin-{unique}@example.com"))
    .fetch_one(&pool)
    .await
    .unwrap();
    // A principal that holds no role directly.
    let principal: i64 = sqlx::query_scalar(
        "INSERT INTO principals (foreign_id, name, kind, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, 'Example', 'slack_dm', '{}', $2, now(), now()) RETURNING id",
    )
    .bind(format!("principal-{unique}"))
    .bind(admin)
    .fetch_one(&pool)
    .await
    .unwrap();
    let role: i64 = sqlx::query_scalar(
        "INSERT INTO roles (foreign_id, name, labels, assign_by_default, created_by_id, created_at, updated_at) \
         VALUES ($1, 'Default', '{}', true, $2, now(), now()) RETURNING id",
    )
    .bind(format!("role-{unique}"))
    .bind(admin)
    .fetch_one(&pool)
    .await
    .unwrap();
    let secret: i64 = sqlx::query_scalar(
        "INSERT INTO static_secrets (name, foreign_id, labels, created_by_id, created_at, updated_at) \
         VALUES ($1, $2, '{}', $3, now(), now()) RETURNING id",
    )
    .bind(format!("secret-{unique}"))
    .bind(format!("secret-foreign-{unique}"))
    .bind(admin)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO grants (role_id, static_secret_id, priority, created_by_id, created_at, updated_at) \
         VALUES ($1, $2, 0, $3, now(), now())",
    )
    .bind(role)
    .bind(secret)
    .bind(admin)
    .execute(&pool)
    .await
    .unwrap();

    let before = version(&pool, principal).await;
    sqlx::query(
        "INSERT INTO secret_sources (static_secret_id, source_type, config, created_at, updated_at) \
         VALUES ($1, 'inline', '{}', now(), now())",
    )
    .bind(secret)
    .execute(&pool)
    .await
    .unwrap();
    let after_source = version(&pool, principal).await;
    sqlx::query(
        "INSERT INTO request_rules (static_secret_id, host, position, created_at, updated_at) \
         VALUES ($1, 'api.example.com', 0, now(), now())",
    )
    .bind(secret)
    .execute(&pool)
    .await
    .unwrap();
    let after_rule = version(&pool, principal).await;

    // Leave no default role behind for later tests.
    sqlx::query("UPDATE roles SET assign_by_default = false WHERE id = $1")
        .bind(role)
        .execute(&pool)
        .await
        .unwrap();

    assert!(
        after_source > before,
        "a new secret source reaches the default role's holders"
    );
    assert!(
        after_rule > after_source,
        "a new request rule reaches the default role's holders"
    );
}
