-- A role can describe how an agent behaves as well as what it may reach: run
-- settings, linked Console skills, and a history of who changed it.

-- Run settings for sessions whose principal holds the role. Every column is
-- optional; an unset column leaves the caller's or deployment's choice alone.
CREATE TABLE public.role_settings (
    role_id bigint PRIMARY KEY REFERENCES public.roles(id) ON DELETE CASCADE,
    description text,
    harness text,
    model text,
    reasoning_effort text,
    repos jsonb NOT NULL DEFAULT '[]'::jsonb,
    updated_by_id bigint REFERENCES public.users(id) ON DELETE SET NULL,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    updated_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    CONSTRAINT role_settings_repos_is_array CHECK (jsonb_typeof(repos) = 'array')
);

-- Console skills a role carries. A session whose principal holds the role can
-- read these skills whatever their own visibility; `always_apply` skills are
-- given to the agent in full at the start of the session.
CREATE TABLE public.role_skills (
    id bigserial PRIMARY KEY,
    role_id bigint NOT NULL REFERENCES public.roles(id) ON DELETE CASCADE,
    skill_id bigint NOT NULL REFERENCES public.skills(id) ON DELETE CASCADE,
    always_apply boolean NOT NULL DEFAULT false,
    created_by_id bigint REFERENCES public.users(id) ON DELETE SET NULL,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now(),
    UNIQUE (role_id, skill_id)
);

CREATE INDEX idx_role_skills_skill_id ON public.role_skills (skill_id);

-- Append-only record of changes to a role: settings, skills, members, and
-- grants. `role_id` carries no foreign key so the history outlives the role.
CREATE TABLE public.role_revisions (
    id bigserial PRIMARY KEY,
    role_id bigint NOT NULL,
    actor_user_id bigint REFERENCES public.users(id) ON DELETE SET NULL,
    action text NOT NULL,
    detail jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_at timestamp(6) without time zone NOT NULL DEFAULT now()
);

CREATE INDEX idx_role_revisions_role_id ON public.role_revisions (role_id, id DESC);
