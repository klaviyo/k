import { setTimeout as delay } from "node:timers/promises";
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
export type WatchSignalPayload = InboundWatchSignal<LinearWatchSignalKind> & {
  kinds?: LinearWatchSignalKind[];
  origin_thread_key?: string;
};
export type IssueIdentifierResolver = (
  issueId: string,
) => Promise<string | undefined>;

export type WatchRelayConfig = {
  apiUrl: string;
  apiKey?: string;
  botUserId?: string;
  issueIdentifiers: ReturnType<typeof createIssueIdentifierCache>;
  fetch?: LinearbotFetch;
  logger?: Logger;
  originThreadKey?: string;
  timeoutMs?: number;
};

export const WATCH_SIGNAL_TYPES = new Set(["Comment", "Issue"]);

const ISSUE_IDENTIFIER = /^[A-Za-z][A-Za-z0-9]*-[1-9]\d*$/;
const ISSUE_URL_IDENTIFIER =
  /\/issue\/([A-Za-z][A-Za-z0-9]*-[1-9]\d*)(?:[/?#]|$)/;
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
  timeoutMs = 1_500,
): Promise<string | undefined> {
  const lookup = client?.client?.rawRequest<{
    issue?: { identifier?: unknown } | null;
  }>(ISSUE_IDENTIFIER_QUERY, { issueId });
  // Bound the whole SDK call, including any OAuth refresh.
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const response = await Promise.race([
      lookup,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => {
          reject(new Error("Linear issue lookup timed out"));
        }, timeoutMs);
      }),
    ]);
    const issue = response?.data?.issue;
    if (issue === null) return undefined;
    const identifier = stringValue(issue?.identifier);
    if (!identifier || !ISSUE_IDENTIFIER.test(identifier)) {
      throw new Error("Linear issue lookup returned no valid identifier");
    }
    return identifier;
  } finally {
    clearTimeout(timer);
  }
}

export function createIssueIdentifierCache(
  lookup: IssueIdentifierResolver,
  logger: Logger = noopLogger,
  maxEntries = 2_000,
  ttlMs = 15 * 60 * 1_000,
) {
  const identifiers = new Map<
    string,
    { identifier: string; expiresAt: number }
  >();
  const inFlight = new Map<string, Promise<string | undefined>>();

  function cachedEntry(issueId: string) {
    const entry = identifiers.get(issueId);
    if (!entry) return undefined;
    identifiers.delete(issueId);
    if (Date.now() >= entry.expiresAt) return undefined;
    identifiers.set(issueId, entry);
    return entry;
  }

  function peek(issueId: string): string | undefined {
    return cachedEntry(issueId)?.identifier;
  }

  function prime(issueId: string, identifier: string): void {
    if (!ISSUE_IDENTIFIER.test(identifier)) return;
    identifiers.delete(issueId);
    identifiers.set(issueId, { identifier, expiresAt: Date.now() + ttlMs });
    if (identifiers.size > maxEntries) {
      const oldest = identifiers.keys().next().value;
      if (oldest !== undefined) identifiers.delete(oldest);
    }
  }

  function resolve(
    issueId: string,
    refresh = false,
  ): Promise<string | undefined> {
    const cached = cachedEntry(issueId);
    if (cached && !refresh) return Promise.resolve(cached.identifier);
    const pending = inFlight.get(issueId);
    if (pending) return pending;

    const request = Promise.resolve()
      .then(() => lookup(issueId))
      .then((identifier) => {
        const primed = cachedEntry(issueId);
        if (primed && primed !== cached) return primed.identifier;
        if (identifier && ISSUE_IDENTIFIER.test(identifier)) {
          prime(issueId, identifier);
          return identifier;
        }
        logger.warn("linearbot_watch_issue_identifier_missing", {
          issue_id: issueId,
        });
      })
      .catch(() => {
        logger.warn("linearbot_watch_issue_identifier_lookup_failed", {
          issue_id: issueId,
        });
        const primed = cachedEntry(issueId);
        return primed !== cached ? primed?.identifier : undefined;
      })
      .finally(() => inFlight.delete(issueId));
    inFlight.set(issueId, request);
    return request;
  }

  return { peek, prime, resolve };
}

function isBotActor(
  payload: JsonObject,
  data: JsonObject,
  botUserId?: string,
): boolean {
  if (!botUserId) return false;
  const actors =
    payload.type === "Issue"
      ? [payload.actor]
      : [payload.actor, data.user, data.botActor, data.userId];
  return actors.some(
    (actor) =>
      actor === botUserId || (isJsonObject(actor) && actor.id === botUserId),
  );
}

function issueUpdatedFrom(payload: JsonObject, data: JsonObject) {
  if (isJsonObject(payload.updatedFrom)) return payload.updatedFrom;
  if (isJsonObject(data.updatedFrom)) return data.updatedFrom;
}

function eventCursor(payload: JsonObject, data: JsonObject): string | undefined {
  return (
    stringValue(data.updatedAt) ??
    stringValue(data.createdAt) ??
    stringValue(payload.createdAt)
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
  const cursor = eventCursor(payload, data);
  const pointer = { resource_key, cursor };

  if (type === "Comment" && action === "create") {
    if (isBotActor(payload, data, options?.botUserId)) return [];
    return [
      {
        kind: "linear.comment",
        ...pointer,
        cursor: stringValue(data.createdAt) ?? cursor,
        debounce_seconds: 5,
      },
    ];
  }
  if (type !== "Issue" || (action !== "update" && action !== "remove"))
    return [];

  const updatedFrom = issueUpdatedFrom(payload, data);
  const stateType = isJsonObject(data.state)
    ? stringValue(data.state.type)?.toLowerCase()
    : undefined;
  const closed =
    (stateType === "completed" || stateType === "canceled") &&
    updatedFrom &&
    ("stateId" in updatedFrom ||
      "completedAt" in updatedFrom ||
      "canceledAt" in updatedFrom);
  const trashed =
    data.trashed === true && (!updatedFrom || "trashed" in updatedFrom);
  const archived =
    typeof data.archivedAt === "string" &&
    (!updatedFrom || "archivedAt" in updatedFrom);
  if (action === "remove" || closed || trashed || archived) {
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

  const matched: [LinearWatchSignalKind, number][] = [];
  if (updatedFrom && "stateId" in updatedFrom) {
    matched.push(["linear.status_changed", 5]);
  }
  if (
    updatedFrom &&
    ("assigneeId" in updatedFrom || "delegateId" in updatedFrom)
  ) {
    matched.push(["linear.assignee_changed", 5]);
  }
  if (
    !updatedFrom ||
    ISSUE_METADATA_FIELDS.some((field) => field in updatedFrom)
  ) {
    matched.push(["linear.issue_updated", 10]);
  }
  const [kind, ...otherKinds] = matched.map(([kind]) => kind);
  if (!kind) return [];
  return [
    {
      kind,
      ...(otherKinds.length > 0 ? { kinds: [kind, ...otherKinds] } : {}),
      ...pointer,
      debounce_seconds: Math.min(...matched.map(([, debounce]) => debounce)),
    },
  ];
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

/** Relays watch signals after verification, independent of webhook acknowledgement. */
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
  const isIssueUpdate = type === "Issue" && action === "update";
  const cachedIdentifier = isIssueUpdate && issueId
    ? config.issueIdentifiers.peek(issueId)
    : undefined;
  const directIdentifier = directIssueIdentifier(payload, data);
  if (issueId && directIdentifier) {
    config.issueIdentifiers.prime(issueId, directIdentifier);
  }
  if (
    type === "Comment"
      ? action !== "create"
      : action !== "update" && action !== "remove"
  )
    return 0;

  const updatedFrom = issueUpdatedFrom(payload, data);
  const teamChanged = isIssueUpdate && updatedFrom && "teamId" in updatedFrom;
  const previousIdentifiers = new Set<string>();
  if (isIssueUpdate) {
    if (Array.isArray(data.previousIdentifiers)) {
      for (const previous of data.previousIdentifiers) {
        if (typeof previous === "string" && ISSUE_IDENTIFIER.test(previous)) {
          previousIdentifiers.add(previous.toLowerCase());
        }
      }
    }
    if (teamChanged && cachedIdentifier) {
      previousIdentifiers.add(cachedIdentifier.toLowerCase());
    }
  }
  const refresh =
    Boolean(teamChanged) ||
    (cachedIdentifier !== undefined &&
      previousIdentifiers.has(cachedIdentifier.toLowerCase()));
  const identifier =
    directIdentifier ??
    (issueId
      ? await config.issueIdentifiers.resolve(issueId, refresh)
      : undefined);
  const signals = identifier
    ? mapLinearWebhookToWatchSignals(payload, identifier, {
        botUserId: config.botUserId,
      })
    : [];
  if (signals.length === 0 && isBotActor(payload, data, config.botUserId))
    return 0;
  if (identifier) previousIdentifiers.delete(identifier.toLowerCase());
  for (const previous of previousIdentifiers) {
    signals.push({
      kind: "linear.issue_updated",
      resource_key: `linear:issue:${previous}`,
      cursor: eventCursor(payload, data),
      debounce_seconds: 10,
    });
  }
  if (signals.length === 0) return 0;

  const fetchFn = config.fetch ?? fetch;
  const url = `${config.apiUrl.replace(/\/+$/, "")}/api/internal/watch/signals`;
  const headers: Record<string, string> = {
    "content-type": "application/json",
  };
  if (config.apiKey) headers.authorization = `Bearer ${config.apiKey}`;
  const logger = config.logger ?? noopLogger;
  const results = await Promise.all(
    signals.map(async (signal) => {
      const body = JSON.stringify({
        ...signal,
        origin_thread_key: config.originThreadKey,
      });
      let status: number | undefined;
      for (let attempt = 0; attempt < 2; attempt += 1) {
        let response: Response | undefined;
        try {
          response = await fetchFn(url, {
            method: "POST",
            headers,
            body,
            signal: AbortSignal.timeout(config.timeoutMs ?? 2_000),
          });
        } catch {
          // A network error or timeout has no HTTP status.
        }
        if (response?.ok) return true;
        status = response?.status;
        const retryable =
          status === undefined ||
          status === 429 ||
          (status >= 500 && status < 600);
        if (!retryable) {
          logger.warn("linearbot_watch_signal_relay_rejected", { status });
          return false;
        }
        if (attempt === 0) await delay(250);
      }
      logger.warn("linearbot_watch_signal_relay_failed", { status });
      return false;
    }),
  );
  return results.filter(Boolean).length;
}
