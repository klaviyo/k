-- 1. Dynamic default roles (`roles.assign_by_default`) cache invalidation.
--
-- Default roles now resolve dynamically across grants, permissions, and role
-- profiles rather than materializing rows into `principal_roles`. Extend the
-- sync-config cache trigger helpers from `0010_sync_config_cache_triggers` so
-- changes to a default role's grants, permissions, secrets, or `assign_by_default`
-- flag invalidate every principal's cached sync config.

CREATE OR REPLACE FUNCTION public.bump_sync_config_all_principals()
RETURNS void
LANGUAGE plpgsql
AS $$
DECLARE
    affected bigint[];
BEGIN
    SELECT array_agg(id ORDER BY id) INTO affected FROM public.principals;
    PERFORM public.bump_sync_config_principals(affected);
END;
$$;

CREATE OR REPLACE FUNCTION public.bump_sync_config_for_grantees(
    p_principal_ids bigint[],
    p_role_ids bigint[]
)
RETURNS void
LANGUAGE plpgsql
AS $$
DECLARE
    affected bigint[];
BEGIN
    IF EXISTS (
        SELECT 1 FROM public.roles
        WHERE id = ANY(COALESCE(p_role_ids, ARRAY[]::bigint[]))
          AND assign_by_default
    ) THEN
        PERFORM public.bump_sync_config_all_principals();
        RETURN;
    END IF;

    SELECT array_agg(DISTINCT pid) INTO affected
    FROM (
        SELECT unnest(COALESCE(p_principal_ids, ARRAY[]::bigint[])) AS pid
        UNION
        SELECT pr.principal_id AS pid
        FROM public.principal_roles pr
        WHERE pr.role_id = ANY(COALESCE(p_role_ids, ARRAY[]::bigint[]))
    ) ids
    WHERE pid IS NOT NULL;

    PERFORM public.bump_sync_config_principals(affected);
END;
$$;

CREATE OR REPLACE FUNCTION public.bump_sync_config_for_secrets(
    p_grant_column text,
    p_secret_ids bigint[]
)
RETURNS void
LANGUAGE plpgsql
AS $$
DECLARE
    affected bigint[];
    touches_default boolean;
BEGIN
    IF p_secret_ids IS NULL OR array_length(p_secret_ids, 1) IS NULL THEN
        RETURN;
    END IF;

    EXECUTE format(
        'SELECT EXISTS (
             SELECT 1 FROM public.grants g
             JOIN public.roles r ON r.id = g.role_id
             WHERE g.%I = ANY($1) AND r.assign_by_default
         )',
        p_grant_column
    )
    INTO touches_default
    USING p_secret_ids;

    IF touches_default THEN
        PERFORM public.bump_sync_config_all_principals();
        RETURN;
    END IF;

    EXECUTE format(
        'SELECT array_agg(DISTINCT pid)
         FROM (
             SELECT principal_id AS pid FROM public.grants
             WHERE %I = ANY($1) AND principal_id IS NOT NULL
             UNION
             SELECT pr.principal_id AS pid FROM public.principal_roles pr
             WHERE pr.role_id IN (
                 SELECT role_id FROM public.grants
                 WHERE %I = ANY($1) AND role_id IS NOT NULL
             )
         ) ids',
        p_grant_column,
        p_grant_column
    )
    INTO affected
    USING p_secret_ids;

    PERFORM public.bump_sync_config_principals(affected);
END;
$$;

CREATE OR REPLACE FUNCTION public.bump_sync_config_for_broker_credentials(
    p_credential_ids bigint[]
)
RETURNS void
LANGUAGE plpgsql
AS $$
DECLARE
    affected bigint[];
    touches_default boolean;
BEGIN
    IF p_credential_ids IS NULL OR array_length(p_credential_ids, 1) IS NULL THEN
        RETURN;
    END IF;

    WITH owner_grants AS (
        SELECT g.principal_id, g.role_id
        FROM public.secret_sources s
        JOIN public.grants g
          ON g.static_secret_id = s.static_secret_id
          OR g.gcp_auth_secret_id = s.gcp_auth_secret_id
          OR g.gcp_id_token_secret_id = s.gcp_id_token_secret_id
          OR g.aws_auth_secret_id = s.aws_auth_secret_id
          OR g.oauth_token_secret_id = s.oauth_token_secret_id
          OR g.pg_dsn_secret_id = s.pg_dsn_secret_id
          OR g.hmac_secret_id = s.hmac_secret_id
          OR g.ssh_key_secret_id = s.ssh_key_secret_id
        WHERE s.source_type = 'token_broker'
          AND s.broker_credential_id = ANY(p_credential_ids)
        UNION
        SELECT g.principal_id, g.role_id
        FROM public.static_secrets ss
        JOIN public.grants g ON g.static_secret_id = ss.id
        WHERE ss.broker_credential_id = ANY(p_credential_ids)
    )
    SELECT EXISTS (
        SELECT 1 FROM owner_grants og
        JOIN public.roles r ON r.id = og.role_id
        WHERE r.assign_by_default
    )
    INTO touches_default;

    IF touches_default THEN
        PERFORM public.bump_sync_config_all_principals();
        RETURN;
    END IF;

    WITH owner_grants AS (
        SELECT g.principal_id, g.role_id
        FROM public.secret_sources s
        JOIN public.grants g
          ON g.static_secret_id = s.static_secret_id
          OR g.gcp_auth_secret_id = s.gcp_auth_secret_id
          OR g.gcp_id_token_secret_id = s.gcp_id_token_secret_id
          OR g.aws_auth_secret_id = s.aws_auth_secret_id
          OR g.oauth_token_secret_id = s.oauth_token_secret_id
          OR g.pg_dsn_secret_id = s.pg_dsn_secret_id
          OR g.hmac_secret_id = s.hmac_secret_id
          OR g.ssh_key_secret_id = s.ssh_key_secret_id
        WHERE s.source_type = 'token_broker'
          AND s.broker_credential_id = ANY(p_credential_ids)
        UNION
        SELECT g.principal_id, g.role_id
        FROM public.static_secrets ss
        JOIN public.grants g ON g.static_secret_id = ss.id
        WHERE ss.broker_credential_id = ANY(p_credential_ids)
    )
    SELECT array_agg(DISTINCT pid) INTO affected
    FROM (
        SELECT principal_id AS pid FROM owner_grants WHERE principal_id IS NOT NULL
        UNION
        SELECT pr.principal_id AS pid
        FROM public.principal_roles pr
        JOIN owner_grants og ON og.role_id = pr.role_id
    ) ids;

    PERFORM public.bump_sync_config_principals(affected);
END;
$$;

CREATE OR REPLACE FUNCTION public.trg_roles_assign_by_default_update()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM new_rows n
        JOIN old_rows o ON o.id = n.id
        WHERE n.assign_by_default IS DISTINCT FROM o.assign_by_default
    ) THEN
        PERFORM public.bump_sync_config_all_principals();
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER trg_roles_assign_by_default_update
AFTER UPDATE OF assign_by_default ON public.roles
REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
FOR EACH STATEMENT
EXECUTE FUNCTION public.trg_roles_assign_by_default_update();

CREATE OR REPLACE FUNCTION public.trg_roles_assign_by_default_delete()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM old_rows WHERE assign_by_default) THEN
        PERFORM public.bump_sync_config_all_principals();
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER trg_roles_assign_by_default_delete
AFTER DELETE ON public.roles
REFERENCING OLD TABLE AS old_rows
FOR EACH STATEMENT
EXECUTE FUNCTION public.trg_roles_assign_by_default_delete();

-- 2. Canonical Slack channel principals.
--
-- Slack channel IDs are globally unique across workspaces. Enforce one
-- canonical `slack_channel` principal per `slack_channel_id` so bindings,
-- grants, and permissions never split across workspace-prefixed aliases.
CREATE UNIQUE INDEX idx_principals_slack_channel_id
    ON public.principals (slack_channel_id)
    WHERE kind = 'slack_channel' AND NULLIF(trim(slack_channel_id), '') IS NOT NULL;
