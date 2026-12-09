CREATE TABLE public.teams (
    id bigserial PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    name text NOT NULL,
    description text,
    created_by_id bigint REFERENCES public.users(id) ON DELETE SET NULL,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    updated_at timestamp(6) without time zone NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX idx_teams_normalized_name ON public.teams (lower(trim(name)));

CREATE TABLE public.team_members (
    id bigserial PRIMARY KEY,
    team_id bigint NOT NULL REFERENCES public.teams(id) ON DELETE CASCADE,
    user_id bigint NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    created_by_id bigint REFERENCES public.users(id) ON DELETE SET NULL,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    updated_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    UNIQUE (team_id, user_id)
);

CREATE INDEX idx_team_members_user_id ON public.team_members (user_id);

ALTER TABLE public.roles
    ADD COLUMN team_id bigint REFERENCES public.teams(id) ON DELETE RESTRICT,
    ADD CONSTRAINT roles_team_not_default CHECK (team_id IS NULL OR NOT assign_by_default);

CREATE INDEX idx_roles_team_id ON public.roles (team_id) WHERE team_id IS NOT NULL;

-- Remove any non-surface human principal assignments left behind by the old
-- member-managed role flow before stripping the label, and invalidate those
-- principals' cached proxy sync configs.
WITH removed AS (
    DELETE FROM public.principal_roles pr
    USING public.roles r, public.principals p
    WHERE pr.role_id = r.id
      AND pr.principal_id = p.id
      AND r.labels->>'managed-by' = 'members'
      AND p.kind NOT IN ('slack_channel', 'discord_channel', 'teams_conversation', 'linear_issue')
    RETURNING pr.principal_id
)
UPDATE public.principals
SET sync_config_cache_version = sync_config_cache_version + 1
WHERE id IN (SELECT DISTINCT principal_id FROM removed);

UPDATE public.roles SET labels = labels - 'managed-by' WHERE labels->>'managed-by' = 'members';
