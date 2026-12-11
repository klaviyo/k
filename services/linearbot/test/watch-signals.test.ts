import { createHmac } from "node:crypto";
import { createMemoryState } from "@chat-adapter/state-memory";
import { describe, expect, test } from "bun:test";
import { createLinearbot } from "../src/index";
import {
  mapLinearWebhookToWatchSignals,
  relayLinearWatchSignals,
} from "../src/watch-signals";

const ISSUE_UUID = "550e8400-e29b-41d4-a716-446655440000";
const ISSUE_UUID_UPPER = ISSUE_UUID.toUpperCase();
const RESOURCE_KEY = `linear:issue:${ISSUE_UUID}`;
const BOT_USER_ID = "bot-user-1";
const WEBHOOK_SECRET = "test-linear-secret";

function sign(body: string): string {
  return createHmac("sha256", WEBHOOK_SECRET).update(body).digest("hex");
}

function commentWebhook(overrides?: {
  action?: string;
  issueId?: string;
  actorId?: string;
  userId?: string;
  botActor?: unknown;
  createdAt?: string;
  body?: string;
}) {
  return {
    type: "Comment",
    action: overrides?.action ?? "create",
    createdAt: "2026-12-10T22:00:00.000Z",
    ...(overrides?.actorId ? { actor: { id: overrides.actorId } } : {}),
    data: {
      id: "comment-1",
      issueId: overrides?.issueId ?? ISSUE_UUID_UPPER,
      body: overrides?.body ?? "secret comment text that must never be forwarded",
      createdAt: overrides?.createdAt ?? "2026-12-10T22:00:01.000Z",
      ...(overrides?.userId
        ? { user: { id: overrides.userId, name: "Ada" } }
        : { user: { id: "human-1", name: "Ada" } }),
      ...(overrides?.botActor !== undefined
        ? { botActor: overrides.botActor }
        : {}),
    },
  };
}

function issueWebhook(overrides?: {
  action?: string;
  id?: string;
  actorId?: string;
  updatedFrom?: Record<string, unknown>;
  stateType?: string;
  trashed?: boolean;
  archivedAt?: string | null;
  updatedAt?: string;
  botActor?: unknown;
}) {
  return {
    type: "Issue",
    action: overrides?.action ?? "update",
    createdAt: "2026-12-10T22:00:00.000Z",
    ...(overrides?.actorId ? { actor: { id: overrides.actorId } } : {}),
    ...(overrides?.updatedFrom ? { updatedFrom: overrides.updatedFrom } : {}),
    data: {
      id: overrides?.id ?? ISSUE_UUID_UPPER,
      identifier: "ENG-123",
      title: "Secret title",
      description: "Secret description",
      updatedAt: overrides?.updatedAt ?? "2026-12-10T22:00:02.000Z",
      ...(overrides?.stateType
        ? { state: { type: overrides.stateType } }
        : {}),
      ...(overrides?.trashed !== undefined
        ? { trashed: overrides.trashed }
        : {}),
      ...(overrides?.archivedAt !== undefined
        ? { archivedAt: overrides.archivedAt }
        : {}),
      ...(overrides?.botActor !== undefined
        ? { botActor: overrides.botActor }
        : {}),
    },
  };
}

describe("mapLinearWebhookToWatchSignals", () => {
  test("maps Comment/create strictly as pointer keyed by lowercase issue UUID", () => {
    const signals = mapLinearWebhookToWatchSignals(commentWebhook(), {
      botUserId: BOT_USER_ID,
      originThreadKey: `linear:${ISSUE_UUID}`,
    });

    expect(signals).toEqual([
      {
        kind: "linear.comment",
        resource_key: RESOURCE_KEY,
        cursor: "2026-12-10T22:00:01.000Z",
        origin_thread_key: `linear:${ISSUE_UUID}`,
        debounce_seconds: 5,
      },
    ]);
    expect(JSON.stringify(signals)).not.toContain("secret comment");
    expect(JSON.stringify(signals)).not.toContain("Ada");
  });

  test("rejects non-UUID issue IDs cleanly", () => {
    expect(
      mapLinearWebhookToWatchSignals(commentWebhook({ issueId: "ENG-123" })),
    ).toEqual([]);
    expect(
      mapLinearWebhookToWatchSignals(issueWebhook({ id: "not-a-uuid" })),
    ).toEqual([]);
  });

  test("maps Issue/update single and batched fields atomically and ignores noise-only fields", () => {
    expect(
      mapLinearWebhookToWatchSignals(
        issueWebhook({ updatedFrom: { stateId: "old-state" } }),
      ),
    ).toEqual([
      {
        kind: "linear.status_changed",
        resource_key: RESOURCE_KEY,
        cursor: "2026-12-10T22:00:02.000Z",
        debounce_seconds: 5,
      },
    ]);

    expect(
      mapLinearWebhookToWatchSignals(
        issueWebhook({
          updatedFrom: { stateId: "old", delegateId: null, teamId: "old-team" },
        }),
      ),
    ).toEqual([
      {
        kind: "linear.status_changed",
        kinds: [
          "linear.status_changed",
          "linear.assignee_changed",
          "linear.issue_updated",
        ],
        resource_key: RESOURCE_KEY,
        cursor: "2026-12-10T22:00:02.000Z",
        debounce_seconds: 5,
      },
    ]);

    expect(
      mapLinearWebhookToWatchSignals(
        issueWebhook({ updatedFrom: { sortOrder: 1, boardOrder: 2 } }),
      ),
    ).toEqual([]);
  });

  test("maps terminal closures (remove, completed, canceled, trashed, archived) even from bot", () => {
    for (const payload of [
      issueWebhook({ action: "remove", actorId: BOT_USER_ID }),
      issueWebhook({
        actorId: BOT_USER_ID,
        stateType: "completed",
        updatedFrom: { stateId: "in-progress" },
      }),
      issueWebhook({
        actorId: BOT_USER_ID,
        stateType: "canceled",
        updatedFrom: { canceledAt: null },
      }),
      issueWebhook({
        actorId: BOT_USER_ID,
        trashed: true,
        updatedFrom: { trashed: false },
      }),
      issueWebhook({
        actorId: BOT_USER_ID,
        archivedAt: "2026-12-10T22:00:02.000Z",
        updatedFrom: { archivedAt: null },
      }),
    ]) {
      expect(
        mapLinearWebhookToWatchSignals(payload, { botUserId: BOT_USER_ID }),
      ).toEqual([
        {
          kind: "linear.issue_closed",
          resource_key: RESOURCE_KEY,
          cursor: "2026-12-10T22:00:02.000Z",
          terminal: true,
          debounce_seconds: 0,
        },
      ]);
    }
  });

  test("does not falsely expire on updates missing updatedFrom for already-completed issues", () => {
    const signals = mapLinearWebhookToWatchSignals(
      issueWebhook({ stateType: "completed" }),
    );
    expect(signals).toEqual([
      {
        kind: "linear.issue_updated",
        resource_key: RESOURCE_KEY,
        cursor: "2026-12-10T22:00:02.000Z",
        debounce_seconds: 10,
      },
    ]);
  });

  test("suppresses bot-authored comments (including string botActor) but allows human updates to bot-created issues", () => {
    expect(
      mapLinearWebhookToWatchSignals(
        commentWebhook({ userId: BOT_USER_ID }),
        { botUserId: BOT_USER_ID },
      ),
    ).toEqual([]);
    expect(
      mapLinearWebhookToWatchSignals(
        commentWebhook({ botActor: BOT_USER_ID }),
        { botUserId: BOT_USER_ID },
      ),
    ).toEqual([]);
    expect(
      mapLinearWebhookToWatchSignals(
        issueWebhook({
          actorId: "human-1",
          botActor: BOT_USER_ID,
          updatedFrom: { title: "old" },
        }),
        { botUserId: BOT_USER_ID },
      ),
    ).toHaveLength(1);
  });
});

describe("relayLinearWatchSignals & webhook integration", () => {
  test("drops 4xx without retry and retries transient 5xx once", async () => {
    const body = JSON.stringify(commentWebhook());

    let clientErrCalls = 0;
    const dropped = await relayLinearWatchSignals(body, {
      apiUrl: "http://api:8000",
      apiKey: "linear-key",
      retryDelayMs: 0,
      fetch: async () => {
        clientErrCalls += 1;
        return new Response("invalid", { status: 422 });
      },
    });
    expect(dropped).toBe(0);
    expect(clientErrCalls).toBe(1);

    let transientCalls = 0;
    const delivered = await relayLinearWatchSignals(body, {
      apiUrl: "http://api:8000",
      apiKey: "linear-key",
      retryDelayMs: 0,
      fetch: async () => {
        transientCalls += 1;
        return new Response("{}", { status: transientCalls === 1 ? 503 : 200 });
      },
    });
    expect(delivered).toBe(1);
    expect(transientCalls).toBe(2);
  });

  test("relays verified Issue/remove in background and rejects unsigned requests with 401", async () => {
    const relayed: unknown[] = [];
    const backgroundTasks: Promise<unknown>[] = [];

    const bot = createLinearbot({
      apiUrl: "http://api:8000",
      apiKey: "linear-key",
      linearApiKey: "lin_api_test",
      linearWebhookSecret: WEBHOOK_SECRET,
      state: createMemoryState(),
      connectStateOnStart: false,
      watchSignals: true,
      fetch: async (input, init) => {
        if (String(input).endsWith("/api/internal/watch/signals")) {
          relayed.push(JSON.parse(String(init?.body)));
          return new Response(JSON.stringify({ ok: true, matched_watches: 1 }), {
            status: 200,
          });
        }
        return new Response(JSON.stringify({ data: { viewer: { id: BOT_USER_ID } } }), {
          status: 200,
        });
      },
    });

    const payload = JSON.stringify(issueWebhook({ action: "remove" }));

    const unsigned = await bot.app.request("/api/webhooks/linear", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: payload,
    });
    expect(unsigned.status).toBe(401);
    expect(relayed).toHaveLength(0);

    const signed = await bot.app.request(
      "/api/webhooks/linear",
      {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "linear-signature": sign(payload),
        },
        body: payload,
      },
      undefined,
      {
        waitUntil: (promise: Promise<unknown>) => {
          backgroundTasks.push(promise);
        },
        passThroughOnException: () => {},
        props: {},
      },
    );
    expect(signed.status).toBe(200);
    await Promise.all(backgroundTasks);
    expect(relayed).toEqual([
      {
        kind: "linear.issue_closed",
        resource_key: RESOURCE_KEY,
        cursor: "2026-12-10T22:00:02.000Z",
        terminal: true,
        debounce_seconds: 0,
      },
    ]);
  });
});
