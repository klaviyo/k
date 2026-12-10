import type {
  InboundWatchSignal,
  LinearWatchSignalKind,
} from "@centaur/watch-events";
import type { Logger } from "chat";
import type {
  JsonObject,
  LinearbotFetch,
  LinearRawRequestClient,
} from "./types";
import { isJsonObject, noopLogger, stringValue } from "./utils";

export type { LinearWatchSignalKind };
export type WatchSignalPayload = InboundWatchSignal<LinearWatchSignalKind>;
export type IssueIdentifierResolver = (
  issueId: string,
) => Promise<string | undefined>;

export type WatchRelayConfig = {
  apiUrl: string;
  apiKey?: string;
  botUserId?: string;
  issueIdentifiers: ReturnType<typeof createIssueIdentifierCache>;
  fetch?: LinearbotFetch;
  timeoutMs?: number;
};

export class WatchSignalRelayError extends Error {
  constructor(
    message: string,
    readonly status = 502,
  ) {
    super(message);
    this.name = "WatchSignalRelayError";
  }
}

export const WATCH_SIGNAL_TYPES = new Set(["Comment", "Issue"]);

const ISSUE_IDENTIFIER = /^[A-Za-z][A-Za-z0-9]*-[1-9]\d*$/;
const ISSUE_URL_IDENTIFIER = /\/issue\/([A-Za-z][A-Za-z0-9]*-\d+)\//;
const ISSUE_METADATA_FIELDS = [
  "title",
  "description",
  "priority",
  "labelIds",
  "cycleId",
  "projectId",
  "projectMilestoneId",
  "dueDate",
  "parentId",
  "estimate",
  "teamId",
];

const ISSUE_IDENTIFIER_QUERY = `
  query LinearWatchIssueIdentifier($issueId: String!) {
    issue(id: $issueId) { identifier }
  }
`;

export async function resolveLinearIssueIdentifier(
  client: LinearRawRequestClient | undefined,
  issueId: string,
): Promise<string | undefined> {
  const response = await client?.client?.rawRequest<{
    issue?: { identifier?: unknown } | null;
  }>(ISSUE_IDENTIFIER_QUERY, { issueId });
  return stringValue(response?.data?.issue?.identifier);
}

export function createIssueIdentifierCache(
  lookup: IssueIdentifierResolver,
  logger: Logger = noopLogger,
  maxEntries = 2_000,
) {
  const identifiers = new Map<string, string>();

  function prime(issueId: string, identifier: string): void {
    if (!ISSUE_IDENTIFIER.test(identifier)) return;
    identifiers.delete(issueId);
    identifiers.set(issueId, identifier);
    if (identifiers.size > maxEntries) {
      const oldest = identifiers.keys().next().value;
      if (oldest !== undefined) identifiers.delete(oldest);
    }
  }

  async function resolve(issueId: string): Promise<string | undefined> {
    const cached = identifiers.get(issueId);
    if (cached) return cached;
    try {
      const identifier = await lookup(issueId);
      const primed = identifiers.get(issueId);
      if (primed) return primed;
      if (identifier && ISSUE_IDENTIFIER.test(identifier)) {
        prime(issueId, identifier);
        return identifier;
      }
      logger.warn("linearbot_watch_issue_identifier_missing", {
        issue_id: issueId,
      });
    } catch {
      logger.warn("linearbot_watch_issue_identifier_lookup_failed", {
        issue_id: issueId,
      });
    }
    return identifiers.get(issueId);
  }

  return { prime, resolve };
}

function isBotActor(
  payload: JsonObject,
  data: JsonObject,
  botUserId?: string,
): boolean {
  if (!botUserId) return false;
  return (
    [payload.actor, data.user, data.botActor].some(
      (actor) => isJsonObject(actor) && actor.id === botUserId,
    ) || data.userId === botUserId
  );
}

/** Maps watch events without forwarding webhook content or author details. */
export function mapLinearWebhookToWatchSignals(
  rawPayload: unknown,
  identifier: string,
  options?: { botUserId?: string },
): WatchSignalPayload[] {
  if (!ISSUE_IDENTIFIER.test(identifier) || !isJsonObject(rawPayload))
    return [];
  const payload = rawPayload;
  const { action, data, type } = payload;
  if (!isJsonObject(data)) return [];

  const resource_key = `linear:issue:${identifier.toLowerCase()}`;
  const createdAt = stringValue(data.createdAt);
  const cursor =
    stringValue(data.updatedAt) ?? createdAt ?? stringValue(payload.createdAt);
  const pointer = { resource_key, cursor };

  if (type === "Comment" && action === "create") {
    if (isBotActor(payload, data, options?.botUserId)) return [];
    return [
      {
        kind: "linear.comment",
        ...pointer,
        cursor: createdAt ?? cursor,
        debounce_seconds: 5,
      },
    ];
  }
  if (type !== "Issue" || (action !== "update" && action !== "remove"))
    return [];

  const updatedFrom = isJsonObject(payload.updatedFrom)
    ? payload.updatedFrom
    : isJsonObject(data.updatedFrom)
      ? data.updatedFrom
      : undefined;
  const stateType = isJsonObject(data.state)
    ? stringValue(data.state.type)?.toLowerCase()
    : undefined;
  const closed =
    (stateType === "completed" || stateType === "canceled") &&
    (!updatedFrom ||
      "stateId" in updatedFrom ||
      "completedAt" in updatedFrom ||
      "canceledAt" in updatedFrom);
  const trashed =
    data.trashed === true && (!updatedFrom || "trashed" in updatedFrom);
  if (action === "remove" || closed || trashed) {
    return [
      {
        kind: "linear.issue_closed",
        ...pointer,
        terminal: true,
        debounce_seconds: 0,
      },
    ];
  }
  if (isBotActor(payload, data, options?.botUserId)) return [];

  const signals: WatchSignalPayload[] = [];
  if (updatedFrom && "stateId" in updatedFrom) {
    signals.push({
      kind: "linear.status_changed",
      ...pointer,
      debounce_seconds: 5,
    });
  }
  if (
    updatedFrom &&
    ("assigneeId" in updatedFrom || "delegateId" in updatedFrom)
  ) {
    signals.push({
      kind: "linear.assignee_changed",
      ...pointer,
      debounce_seconds: 5,
    });
  }
  if (
    !updatedFrom ||
    ISSUE_METADATA_FIELDS.some((field) => field in updatedFrom)
  ) {
    signals.push({
      kind: "linear.issue_updated",
      ...pointer,
      debounce_seconds: 10,
    });
  }
  return signals;
}

function directIssueIdentifier(
  payload: JsonObject,
  data: JsonObject,
): string | undefined {
  const issue = isJsonObject(data.issue) ? data.issue : undefined;
  const teamKey = isJsonObject(data.team)
    ? stringValue(data.team.key)
    : undefined;
  const teamIdentifier =
    teamKey && typeof data.number === "number"
      ? `${teamKey}-${data.number}`
      : undefined;
  const candidates =
    payload.type === "Issue"
      ? [stringValue(data.identifier), teamIdentifier]
      : [stringValue(issue?.identifier)];
  candidates.push(stringValue(payload.url)?.match(ISSUE_URL_IDENTIFIER)?.[1]);
  return candidates.find(
    (identifier) =>
      identifier !== undefined && ISSUE_IDENTIFIER.test(identifier),
  );
}

/** Waits for the internal watch API before the verified webhook is acknowledged. */
export async function relayLinearWatchSignals(
  rawBody: string,
  config: WatchRelayConfig,
): Promise<number> {
  let payload: unknown;
  try {
    payload = JSON.parse(rawBody);
  } catch {
    return 0;
  }
  if (!isJsonObject(payload)) return 0;
  const { action, data, type } = payload;
  if (
    typeof type !== "string" ||
    !WATCH_SIGNAL_TYPES.has(type) ||
    !isJsonObject(data)
  )
    return 0;

  const issueId =
    type === "Issue"
      ? stringValue(data.id)
      : (stringValue(data.issueId) ??
        (isJsonObject(data.issue) ? stringValue(data.issue.id) : undefined));
  const directIdentifier = directIssueIdentifier(payload, data);
  if (issueId && directIdentifier)
    config.issueIdentifiers.prime(issueId, directIdentifier);
  if (
    type === "Comment"
      ? action !== "create"
      : action !== "update" && action !== "remove"
  )
    return 0;

  const identifier =
    directIdentifier ??
    (issueId ? await config.issueIdentifiers.resolve(issueId) : undefined);
  if (!identifier) return 0;
  const signals = mapLinearWebhookToWatchSignals(payload, identifier, {
    botUserId: config.botUserId,
  });
  if (signals.length === 0) return 0;

  const fetchFn = config.fetch ?? fetch;
  const url = `${config.apiUrl.replace(/\/+$/, "")}/api/internal/watch/signals`;
  const headers: Record<string, string> = {
    "content-type": "application/json",
  };
  if (config.apiKey) headers.authorization = `Bearer ${config.apiKey}`;
  const timeout = AbortSignal.timeout(config.timeoutMs ?? 2_000);
  for (const signal of signals) {
    let response: Response;
    try {
      response = await fetchFn(url, {
        method: "POST",
        headers,
        body: JSON.stringify(signal),
        signal: timeout,
      });
    } catch {
      throw new WatchSignalRelayError("watch signal relay network error");
    }
    if (!response.ok) {
      throw new WatchSignalRelayError(
        `watch signal relay returned HTTP ${response.status}`,
        response.status === 503 ? 503 : 502,
      );
    }
  }
  return signals.length;
}
