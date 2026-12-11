import {
  postWatchSignals,
  WatchSignalRelayError,
  type InboundWatchSignal,
  type LinearWatchSignalKind,
} from "@centaur/watch-events";
import type { Logger } from "chat";
import type { JsonObject, LinearbotFetch } from "./types";
import { isJsonObject, noopLogger, stringValue } from "./utils";

export { WatchSignalRelayError };
export type { LinearWatchSignalKind };
export type WatchSignalPayload = InboundWatchSignal<LinearWatchSignalKind>;

export type WatchRelayConfig = {
  apiUrl: string;
  apiKey?: string;
  botUserId?: string;
  fetch?: LinearbotFetch;
  logger?: Logger;
  originThreadKey?: string;
  timeoutMs?: number;
  retryDelayMs?: number;
};

export const WATCH_SIGNAL_TYPES = new Set(["Comment", "Issue"]);

const ISSUE_UUID =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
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

function extractIssueUuid(payload: JsonObject, data: JsonObject): string | undefined {
  const candidate =
    payload.type === "Issue"
      ? stringValue(data.id)
      : (stringValue(data.issueId) ??
        (isJsonObject(data.issue) ? stringValue(data.issue.id) : undefined));
  if (!candidate || !ISSUE_UUID.test(candidate)) return undefined;
  return candidate.toLowerCase();
}

/** Maps Linear watch events strictly as pointers keyed on immutable issue UUID. */
export function mapLinearWebhookToWatchSignals(
  rawPayload: unknown,
  options?: { botUserId?: string; originThreadKey?: string },
): WatchSignalPayload[] {
  if (!isJsonObject(rawPayload)) return [];
  const payload = rawPayload;
  const { action, data, type } = payload;
  if (!isJsonObject(data)) return [];

  const issueUuid = extractIssueUuid(payload, data);
  if (!issueUuid) return [];

  const resource_key = `linear:issue:${issueUuid}`;
  const cursor = eventCursor(payload, data);
  const pointer = {
    resource_key,
    ...(cursor ? { cursor } : {}),
    ...(options?.originThreadKey
      ? { origin_thread_key: options.originThreadKey }
      : {}),
  };

  if (type === "Comment" && action === "create") {
    if (isBotActor(payload, data, options?.botUserId)) return [];
    const commentCursor = stringValue(data.createdAt) ?? cursor;
    return [
      {
        kind: "linear.comment",
        ...pointer,
        ...(commentCursor ? { cursor: commentCursor } : {}),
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
  const [kind, ...otherKinds] = matched.map(([matchedKind]) => matchedKind);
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

/** Relays Linear watch signals after signature verification via the shared helper. */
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
  if (typeof payload.type !== "string" || !WATCH_SIGNAL_TYPES.has(payload.type))
    return 0;

  const signals = mapLinearWebhookToWatchSignals(payload, {
    botUserId: config.botUserId,
    originThreadKey: config.originThreadKey,
  });
  if (signals.length === 0) return 0;

  const logger = config.logger ?? noopLogger;
  try {
    return await postWatchSignals(signals, {
      apiUrl: config.apiUrl,
      apiKey: config.apiKey,
      fetch: config.fetch,
      timeoutMs: config.timeoutMs,
      retries: 1,
      retryDelayMs: config.retryDelayMs,
      ignoreClientErrors: true,
      onClientError: ({ status }) => {
        logger.warn("linearbot_watch_signal_relay_rejected", { status });
      },
    });
  } catch (error) {
    logger.warn("linearbot_watch_signal_relay_failed", {
      status: error instanceof WatchSignalRelayError ? error.status : undefined,
      error: error instanceof Error ? error.message : String(error),
    });
    return 0;
  }
}
