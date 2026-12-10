import { createHmac } from "node:crypto";
import { afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { createMemoryState } from "@chat-adapter/state-memory";
import { createLinearbot, type LinearbotOptions } from "../src/index";
import { noopLogger } from "../src/utils";
import {
  createIssueIdentifierCache,
  mapLinearWebhookToWatchSignals,
  relayLinearWatchSignals,
  type LinearWatchSignalKind,
  type WatchSignalPayload,
} from "../src/watch-signals";

const ISSUE_ID = "ec76758c-fa2e-4b0f-8d05-df36bbc76860";
const IDENTIFIER = "ENG-123";
const RESOURCE_KEY = "linear:issue:eng-123";
const BOT_USER_ID = "bot-user-1";
const WEBHOOK_SECRET = "linearbot-watch-test-secret";
const CREATED = "2026-12-10T16:00:00.000Z";
const UPDATED = "2026-12-10T16:01:00.000Z";

function comment(data: Record<string, unknown> = {}) {
  return {
    action: "create",
    type: "Comment",
    webhookTimestamp: Date.now(),
    data: {
      issueId: ISSUE_ID,
      createdAt: CREATED,
      updatedAt: UPDATED,
      ...data,
    },
  };
}

function issue(data: Record<string, unknown> = {}, action = "update") {
  return {
    action,
    type: "Issue",
    webhookTimestamp: Date.now(),
    data: { id: ISSUE_ID, identifier: IDENTIFIER, updatedAt: UPDATED, ...data },
  };
}

function signal(
  kind: LinearWatchSignalKind,
  debounce_seconds: number,
  cursor = UPDATED,
) {
  return { kind, resource_key: RESOURCE_KEY, cursor, debounce_seconds };
}

describe("Linear watch signal mapping", () => {
  it("uses comment creation time and sends only the pointer", () => {
    const payload = comment({ body: "private comment", user: { name: "Ada" } });
    expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual([
      signal("linear.comment", 5, CREATED),
    ]);
  });

  it("falls back to the webhook time and validates the identifier", () => {
    const payload = { ...issue({ updatedAt: undefined }), createdAt: CREATED };
    expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual([
      signal("linear.issue_updated", 10, CREATED),
    ]);
    expect(mapLinearWebhookToWatchSignals(payload, "ENG-0123")).toEqual([]);
  });

  it.each([
    [{ stateId: "old-state" }, [signal("linear.status_changed", 5)]],
    [{ assigneeId: null }, [signal("linear.assignee_changed", 5)]],
    [{ delegateId: null }, [signal("linear.assignee_changed", 5)]],
    [
      { title: "old title", description: "private description" },
      [signal("linear.issue_updated", 10)],
    ],
    [{ sortOrder: 1, boardOrder: 2, updatedAt: CREATED }, []],
    [
      { stateId: "old-state", delegateId: null, labelIds: [] },
      [
        signal("linear.status_changed", 5),
        signal("linear.assignee_changed", 5),
        signal("linear.issue_updated", 10),
      ],
    ],
  ] satisfies [Record<string, unknown>, WatchSignalPayload[]][])(
    "maps fields in updatedFrom %j",
    (updatedFrom, expected) => {
      const payload = { ...issue(), updatedFrom };
      expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual(
        expected,
      );
    },
  );

  it("uses nested updatedFrom only when the envelope has no object", () => {
    const payload = issue({ updatedFrom: { dueDate: null } });
    expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual([
      signal("linear.issue_updated", 10),
    ]);
    expect(
      mapLinearWebhookToWatchSignals(
        { ...payload, updatedFrom: {} },
        IDENTIFIER,
      ),
    ).toEqual([]);
  });

  it.each([
    issue({
      state: { type: "completed" },
      updatedFrom: { stateId: "old-state" },
    }),
    issue({ state: { type: "Canceled" }, updatedFrom: { canceledAt: null } }),
    issue({ state: { type: "completed" } }),
    issue({ trashed: true, updatedFrom: { trashed: false } }),
    issue({}, "remove"),
  ])("always maps terminal events, including those from the bot", (payload) => {
    expect(
      mapLinearWebhookToWatchSignals(
        { ...payload, actor: { id: BOT_USER_ID } },
        IDENTIFIER,
        { botUserId: BOT_USER_ID },
      ),
    ).toEqual([{ ...signal("linear.issue_closed", 0), terminal: true }]);
  });

  it("keeps an unrelated edit to a completed or trashed issue nonterminal", () => {
    const payload = issue({
      state: { type: "completed" },
      trashed: true,
      updatedFrom: { title: "old" },
    });
    expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual([
      signal("linear.issue_updated", 10),
    ]);
  });

  it.each([
    { ...comment(), actor: { id: BOT_USER_ID } },
    comment({ user: { id: BOT_USER_ID } }),
    comment({ userId: BOT_USER_ID }),
    issue({ botActor: { id: BOT_USER_ID } }),
  ])("suppresses nonterminal bot activity", (payload) => {
    expect(
      mapLinearWebhookToWatchSignals(payload, IDENTIFIER, {
        botUserId: BOT_USER_ID,
      }),
    ).toEqual([]);
  });
});

function recordingRelay(
  lookup = mock(async (_id: string): Promise<string | undefined> => IDENTIFIER),
) {
  const fetch = mock(
    async (_url: RequestInfo | URL, _init?: RequestInit) =>
      new Response(null, { status: 204 }),
  );
  const config = {
    apiUrl: "http://api.example/",
    apiKey: "test-api-key",
    issueIdentifiers: createIssueIdentifierCache(lookup),
    fetch,
  };
  const relay = (payload: unknown) =>
    relayLinearWatchSignals(JSON.stringify(payload), config);
  return { config, fetch, lookup, relay };
}

describe("Linear watch signal relay", () => {
  it.each([
    comment({ issue: { identifier: IDENTIFIER } }),
    {
      ...comment(),
      url: "https://linear.app/acme/issue/ENG-123/example#comment-1",
    },
  ])(
    "relays direct comment identifiers and primes the cache",
    async (payload) => {
      const { config, fetch, lookup, relay } = recordingRelay();
      expect(await relay(payload)).toBe(1);
      expect(await relay(comment())).toBe(1);
      expect(lookup).not.toHaveBeenCalled();
      expect(fetch).toHaveBeenCalledTimes(2);
      const [url, request] = fetch.mock.calls[0]!;
      expect(url).toBe("http://api.example/api/internal/watch/signals");
      expect(request?.method).toBe("POST");
      expect(request?.headers).toEqual({
        "content-type": "application/json",
        authorization: `Bearer ${config.apiKey}`,
      });
      expect(JSON.parse(String(request?.body))).toEqual(
        signal("linear.comment", 5, CREATED),
      );
      expect(request?.signal).toBeInstanceOf(AbortSignal);
    },
  );

  it.each([
    issue({}, "create"),
    issue(
      { identifier: undefined, team: { key: "ENG" }, number: 123 },
      "create",
    ),
    {
      ...issue({ identifier: undefined }, "create"),
      url: "https://linear.app/acme/issue/ENG-123/example",
    },
  ])(
    "primes the cache from Issue/create without emitting a signal",
    async (payload) => {
      const { fetch, lookup, relay } = recordingRelay();
      expect(await relay(payload)).toBe(0);
      expect(await relay(comment())).toBe(1);
      expect(lookup).not.toHaveBeenCalled();
      expect(fetch).toHaveBeenCalledTimes(1);
    },
  );

  it("looks up a UUID once and reuses the positive result", async () => {
    const { lookup, relay } = recordingRelay();
    expect(await relay(comment())).toBe(1);
    expect(await relay(comment())).toBe(1);
    expect(lookup).toHaveBeenCalledTimes(1);
    expect(lookup).toHaveBeenCalledWith(ISSUE_ID);
  });

  it("evicts the oldest cached identifier at capacity", async () => {
    const lookup = mock(async () => IDENTIFIER);
    const cache = createIssueIdentifierCache(lookup, noopLogger, 1);
    cache.prime(ISSUE_ID, IDENTIFIER);
    cache.prime("another-issue", "ENG-456");
    expect(await cache.resolve("another-issue")).toBe("ENG-456");
    expect(lookup).not.toHaveBeenCalled();
    expect(await cache.resolve(ISSUE_ID)).toBe(IDENTIFIER);
    expect(lookup).toHaveBeenCalledWith(ISSUE_ID);
  });

  it("logs a miss or lookup failure and allows later requests to resolve", async () => {
    const warn = mock(noopLogger.warn);
    const lookup = mock(
      async (_id: string): Promise<string | undefined> => IDENTIFIER,
    )
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error("not found"));
    const { config, fetch } = recordingRelay(lookup);
    config.issueIdentifiers = createIssueIdentifierCache(lookup, {
      ...noopLogger,
      warn,
    });
    const raw = JSON.stringify(comment());
    expect(await relayLinearWatchSignals(raw, config)).toBe(0);
    expect(await relayLinearWatchSignals(raw, config)).toBe(0);
    expect(await relayLinearWatchSignals(raw, config)).toBe(1);
    expect(warn).toHaveBeenCalledTimes(2);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it("skips malformed bodies and unsupported actions and events", async () => {
    const { config, fetch, lookup, relay } = recordingRelay();
    expect(await relayLinearWatchSignals("{", config)).toBe(0);
    expect(await relay({ ...comment(), action: "remove" })).toBe(0);
    expect(await relay({ ...comment(), type: "AgentSessionEvent" })).toBe(0);
    expect(fetch).not.toHaveBeenCalled();
    expect(lookup).not.toHaveBeenCalled();
  });
});

describe("Linear watch webhook", () => {
  let linearApi: ReturnType<typeof Bun.serve>;
  let lookupRequests: { issueId: string; authorization: string | null }[];
  let tokensMinted: number;

  beforeEach(() => {
    lookupRequests = [];
    tokensMinted = 0;
    linearApi = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(request) {
        if (new URL(request.url).pathname === "/oauth/token") {
          tokensMinted += 1;
          return Response.json({
            access_token: `minted-${tokensMinted}`,
            expires_in: 86400,
          });
        }
        const { query, variables } = (await request.json()) as {
          query: string;
          variables: { issueId: string };
        };
        if (query.includes("LinearWatchIssueIdentifier")) {
          const authorization = request.headers.get("authorization");
          lookupRequests.push({ issueId: variables.issueId, authorization });
          if (authorization === "Bearer minted-1") {
            return Response.json(
              { errors: [{ message: "expired token" }] },
              { status: 401 },
            );
          }
          return Response.json({ data: { issue: { identifier: IDENTIFIER } } });
        }
        return Response.json({
          data: { viewer: { id: BOT_USER_ID, organization: { id: "org-1" } } },
        });
      },
    });
  });

  afterEach(() => linearApi.stop(true));

  function webhook(
    fetch: LinearbotOptions["fetch"],
    options: Partial<LinearbotOptions> = {},
  ) {
    const { app } = createLinearbot({
      apiUrl: "http://api.example",
      connectStateOnStart: false,
      linearAccessToken: "test-token",
      linearApiUrl: new URL("graphql", linearApi.url).toString(),
      linearWebhookSecret: WEBHOOK_SECRET,
      state: createMemoryState(),
      watchSignals: true,
      ...options,
      fetch,
    });
    return (payload: unknown, signed = true) => {
      const body = JSON.stringify(payload);
      const headers: Record<string, string> = {
        "content-type": "application/json",
      };
      if (signed) {
        headers["linear-signature"] = createHmac("sha256", WEBHOOK_SECRET)
          .update(body)
          .digest("hex");
      }
      return app.request("/api/webhooks/linear", {
        method: "POST",
        headers,
        body,
      });
    };
  }

  it("rejects unsigned requests before resolving or relaying", async () => {
    const { fetch, lookup } = recordingRelay();
    const post = webhook(fetch, { watchResolveIssueIdentifier: lookup });
    expect((await post(comment(), false)).status).toBe(401);
    expect(lookup).not.toHaveBeenCalled();
    expect(fetch).not.toHaveBeenCalled();
  });

  it("relays a bot-authored removal outside the awaited session handoff", async () => {
    const { fetch } = recordingRelay();
    const post = webhook(fetch);
    expect(
      (await post({ ...issue({}, "remove"), actor: { id: BOT_USER_ID } }))
        .status,
    ).toBe(200);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({
      ...signal("linear.issue_closed", 0),
      terminal: true,
    });
  });

  it("uses the adapter's GraphQL client and refreshes a rejected OAuth token", async () => {
    const { fetch } = recordingRelay();
    const post = webhook(fetch, {
      linearClientCredentials: {
        clientId: "client-id",
        clientSecret: "client-secret",
      },
      linearOAuthTokenUrl: new URL("oauth/token", linearApi.url).toString(),
    });
    expect((await post(comment())).status).toBe(200);
    expect((await post(comment())).status).toBe(200);
    expect(tokensMinted).toBe(2);
    expect(lookupRequests).toEqual([
      { issueId: ISSUE_ID, authorization: "Bearer minted-1" },
      { issueId: ISSUE_ID, authorization: "Bearer minted-2" },
    ]);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("filters the initialized adapter's bot id for nonterminal signals", async () => {
    const { fetch } = recordingRelay();
    const post = webhook(fetch);
    expect(
      (
        await post(
          comment({ userId: BOT_USER_ID, issue: { identifier: IDENTIFIER } }),
        )
      ).status,
    ).toBe(200);
    expect(fetch).not.toHaveBeenCalled();
  });

  it.each([
    [503, 503],
    [500, 502],
  ])(
    "returns %d upstream failure as %d and relays on retry",
    async (upstream, expected) => {
      const { fetch } = recordingRelay();
      fetch.mockResolvedValueOnce(new Response(null, { status: upstream }));
      const post = webhook(fetch);
      const payload = issue({}, "remove");
      expect((await post(payload)).status).toBe(expected);
      expect((await post(payload)).status).toBe(200);
      expect(fetch).toHaveBeenCalledTimes(2);
    },
  );

  it("returns 502 on a transport failure", async () => {
    const { fetch } = recordingRelay();
    fetch.mockRejectedValueOnce(new Error("transport failure"));
    expect((await webhook(fetch)(issue({}, "remove"))).status).toBe(502);
  });

  it("skips watch relays when disabled", async () => {
    const { fetch, lookup } = recordingRelay();
    const post = webhook(fetch, {
      watchSignals: false,
      watchResolveIssueIdentifier: lookup,
    });
    expect((await post(comment())).status).toBe(200);
    expect((await post(issue({}, "remove"))).status).toBe(200);
    expect(lookup).not.toHaveBeenCalled();
    expect(fetch).not.toHaveBeenCalled();
  });
});
