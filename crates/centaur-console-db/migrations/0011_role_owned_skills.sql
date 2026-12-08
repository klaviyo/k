-- A skill can belong to a role instead of to the shared skill catalog. A
-- role-owned skill is written and read through its role only: it is left out
-- of the catalog, of every user's own skills, and of the skills listed in an
-- agent's prompt. Deleting the role hands the skill back to its author as an
-- ordinary private skill rather than deleting what someone wrote.
ALTER TABLE public.skills
    ADD COLUMN role_id bigint REFERENCES public.roles(id) ON DELETE SET NULL;

CREATE INDEX idx_skills_role_id ON public.skills (role_id) WHERE role_id IS NOT NULL;
