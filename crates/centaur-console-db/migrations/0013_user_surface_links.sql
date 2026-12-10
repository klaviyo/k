-- Dedicated non-login table linking external surface actors (for example
-- Slack user IDs) to active Console users. Kept separate from
-- `user_identities` so surface links can never authenticate a Console login.

CREATE TABLE public.user_surface_links (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    provider character varying NOT NULL,
    subject character varying NOT NULL,
    team_id character varying,
    email character varying,
    source character varying NOT NULL,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    updated_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    CONSTRAINT user_surface_links_source_check CHECK (
        source IN ('verified_email_match', 'manual_link', 'admin_link')
    ),
    CONSTRAINT user_surface_links_provider_nonempty CHECK (btrim(provider) <> ''),
    CONSTRAINT user_surface_links_subject_nonempty CHECK (btrim(subject) <> ''),
    CONSTRAINT user_surface_links_provider_subject_key UNIQUE (provider, subject),
    CONSTRAINT user_surface_links_user_provider_key UNIQUE (user_id, provider)
);

CREATE INDEX idx_user_surface_links_user_id ON public.user_surface_links (user_id);

-- Sync-config cache invalidation triggers (statement-level, matching 0010).
-- Inserting, updating, or deleting a surface link invalidates every affected
-- `console_user` and Slack principal so iron-proxy refreshes promptly.
CREATE OR REPLACE FUNCTION public.bump_sync_config_for_surface_links(
    p_user_ids bigint[],
    p_slack_subjects text[]
)
RETURNS void
LANGUAGE plpgsql
AS $$
DECLARE
    affected bigint[];
BEGIN
    IF (p_user_ids IS NULL OR array_length(p_user_ids, 1) IS NULL)
       AND (p_slack_subjects IS NULL OR array_length(p_slack_subjects, 1) IS NULL)
    THEN
        RETURN;
    END IF;

    SELECT array_agg(DISTINCT pid) INTO affected
    FROM (
        SELECT p.id AS pid
        FROM public.principals p
        WHERE p.console_user_id = ANY(COALESCE(p_user_ids, ARRAY[]::bigint[]))
        UNION
        SELECT p.id AS pid
        FROM public.principals p
        WHERE p.slack_user_id IS NOT NULL
          AND lower(btrim(p.slack_user_id)) = ANY(COALESCE(p_slack_subjects, ARRAY[]::text[]))
    ) ids
    WHERE pid IS NOT NULL;

    PERFORM public.bump_sync_config_principals(affected);
END;
$$;

CREATE OR REPLACE FUNCTION public.trg_user_surface_links_insert_sync_config()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    u_ids bigint[];
    s_subjects text[];
BEGIN
    SELECT array_agg(DISTINCT user_id) FILTER (WHERE user_id IS NOT NULL),
           array_agg(DISTINCT lower(btrim(subject)))
               FILTER (WHERE provider = 'slack' AND btrim(subject) <> '')
    INTO u_ids, s_subjects
    FROM new_rows;
    PERFORM public.bump_sync_config_for_surface_links(u_ids, s_subjects);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION public.trg_user_surface_links_delete_sync_config()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    u_ids bigint[];
    s_subjects text[];
BEGIN
    SELECT array_agg(DISTINCT user_id) FILTER (WHERE user_id IS NOT NULL),
           array_agg(DISTINCT lower(btrim(subject)))
               FILTER (WHERE provider = 'slack' AND btrim(subject) <> '')
    INTO u_ids, s_subjects
    FROM old_rows;
    PERFORM public.bump_sync_config_for_surface_links(u_ids, s_subjects);
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION public.trg_user_surface_links_update_sync_config()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    u_ids bigint[];
    s_subjects text[];
BEGIN
    WITH touched AS (
        SELECT user_id, provider, subject FROM old_rows
        UNION ALL
        SELECT user_id, provider, subject FROM new_rows
    )
    SELECT array_agg(DISTINCT user_id) FILTER (WHERE user_id IS NOT NULL),
           array_agg(DISTINCT lower(btrim(subject)))
               FILTER (WHERE provider = 'slack' AND btrim(subject) <> '')
    INTO u_ids, s_subjects
    FROM touched;
    PERFORM public.bump_sync_config_for_surface_links(u_ids, s_subjects);
    RETURN NULL;
END;
$$;

CREATE TRIGGER trg_user_surface_links_ins_sync_config
    AFTER INSERT ON public.user_surface_links
    REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT
    EXECUTE FUNCTION public.trg_user_surface_links_insert_sync_config();

CREATE TRIGGER trg_user_surface_links_del_sync_config
    AFTER DELETE ON public.user_surface_links
    REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT
    EXECUTE FUNCTION public.trg_user_surface_links_delete_sync_config();

CREATE TRIGGER trg_user_surface_links_upd_sync_config
    AFTER UPDATE ON public.user_surface_links
    REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT
    EXECUTE FUNCTION public.trg_user_surface_links_update_sync_config();
