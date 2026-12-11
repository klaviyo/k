import { isJsonObject, stringValue } from "./utils";

/**
 * PII-free structural summary of a verified Linear webhook payload.
 *
 * Captures only schema-level metadata (event type/action, sorted object key
 * names, actor type, and presence booleans for email fields) so operators can
 * inspect live Linear payload shapes without logging emails, names, titles,
 * bodies, URLs, or secrets.
 */
export type LinearWebhookShape = {
  action?: string;
  actor_keys?: string[];
  actor_type?: string;
  activity_user_keys?: string[];
  agent_activity_keys?: string[];
  agent_session_keys?: string[];
  creator_keys?: string[];
  data_keys?: string[];
  data_user_keys?: string[];
  has_activity_user_email?: boolean;
  has_actor_email?: boolean;
  has_creator_email?: boolean;
  has_data_user_email?: boolean;
  top_level_keys: string[];
  type?: string;
  updated_from_keys?: string[];
};

const MAX_KEYS = 40;

function sortedKeys(value: unknown): string[] | undefined {
  if (!isJsonObject(value)) return undefined;
  return Object.keys(value).sort().slice(0, MAX_KEYS);
}

function hasNonEmptyString(value: unknown, key: string): boolean | undefined {
  if (!isJsonObject(value)) return undefined;
  return Boolean(stringValue(value[key]));
}

export function summarizeLinearWebhookShape(
  rawBody: string,
): LinearWebhookShape | null {
  let payload: unknown;
  try {
    payload = JSON.parse(rawBody);
  } catch {
    return null;
  }
  if (!isJsonObject(payload)) return null;

  const actor = isJsonObject(payload.actor) ? payload.actor : undefined;
  const agentSession = isJsonObject(payload.agentSession)
    ? payload.agentSession
    : undefined;
  const creator = isJsonObject(agentSession?.creator)
    ? agentSession.creator
    : undefined;
  const agentActivity = isJsonObject(payload.agentActivity)
    ? payload.agentActivity
    : undefined;
  const activityUser = isJsonObject(agentActivity?.user)
    ? agentActivity.user
    : undefined;
  const data = isJsonObject(payload.data) ? payload.data : undefined;
  const dataUser = isJsonObject(data?.user) ? data.user : undefined;

  const type = stringValue(payload.type);
  const action = stringValue(payload.action);
  const actorType = stringValue(actor?.type);
  const actorKeys = sortedKeys(actor);
  const agentSessionKeys = sortedKeys(agentSession);
  const creatorKeys = sortedKeys(creator);
  const agentActivityKeys = sortedKeys(agentActivity);
  const activityUserKeys = sortedKeys(activityUser);
  const dataKeys = sortedKeys(data);
  const dataUserKeys = sortedKeys(dataUser);
  const updatedFromKeys = sortedKeys(payload.updatedFrom);
  const hasActorEmail = hasNonEmptyString(actor, "email");
  const hasCreatorEmail = hasNonEmptyString(creator, "email");
  const hasActivityUserEmail = hasNonEmptyString(activityUser, "email");
  const hasDataUserEmail = hasNonEmptyString(dataUser, "email");

  return {
    ...(type ? { type } : {}),
    ...(action ? { action } : {}),
    top_level_keys: sortedKeys(payload) ?? [],
    ...(actorType ? { actor_type: actorType } : {}),
    ...(actorKeys ? { actor_keys: actorKeys } : {}),
    ...(hasActorEmail !== undefined ? { has_actor_email: hasActorEmail } : {}),
    ...(agentSessionKeys ? { agent_session_keys: agentSessionKeys } : {}),
    ...(creatorKeys ? { creator_keys: creatorKeys } : {}),
    ...(hasCreatorEmail !== undefined
      ? { has_creator_email: hasCreatorEmail }
      : {}),
    ...(agentActivityKeys ? { agent_activity_keys: agentActivityKeys } : {}),
    ...(activityUserKeys ? { activity_user_keys: activityUserKeys } : {}),
    ...(hasActivityUserEmail !== undefined
      ? { has_activity_user_email: hasActivityUserEmail }
      : {}),
    ...(dataKeys ? { data_keys: dataKeys } : {}),
    ...(dataUserKeys ? { data_user_keys: dataUserKeys } : {}),
    ...(hasDataUserEmail !== undefined
      ? { has_data_user_email: hasDataUserEmail }
      : {}),
    ...(updatedFromKeys ? { updated_from_keys: updatedFromKeys } : {}),
  };
}
