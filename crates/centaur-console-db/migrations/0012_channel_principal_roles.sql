-- A Slack channel can be named by more than one principal (with and without
-- its workspace in the foreign id). Give each the roles any of the others hold,
-- so a role bound to the channel applies whichever principal a session uses.
INSERT INTO public.principal_roles (principal_id, role_id, created_at, updated_at)
SELECT DISTINCT me.id, pr.role_id, now(), now()
FROM public.principals me
JOIN public.principals sibling
  ON sibling.kind = 'slack_channel'
 AND sibling.id <> me.id
 AND sibling.slack_channel_id = me.slack_channel_id
JOIN public.principal_roles pr ON pr.principal_id = sibling.id
WHERE me.kind = 'slack_channel'
  AND NULLIF(trim(me.slack_channel_id), '') IS NOT NULL
ON CONFLICT (principal_id, role_id) DO NOTHING;
