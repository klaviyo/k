import { createHmac } from "node:crypto";
import { afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { createMemoryState } from "@chat-adapter/state-memory";
import { createLinearbot, type LinearbotOptions } from "../src/index";
import { noopLogger } from "../src/utils";
import {
  createIssueIdentifierCache,
  mapLinearWebhookToWatchSignals,
  relayLinearWatchSignals,
  resolveLinearIssueIdentifier,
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
        {
          ...signal("linear.status_changed", 5),
          kinds: [
            "linear.status_changed",
            "linear.assignee_changed",
            "linear.issue_updated",
          ],
        },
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
    issue({ trashed: true, updatedFrom: { trashed: false } }),
    issue({ archivedAt: UPDATED, updatedFrom: { archivedAt: null } }),
    issue({ archivedAt: UPDATED }),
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

  it("keeps an unrelated edit to a completed, archived or trashed issue nonterminal", () => {
    const payload = issue({
      state: { type: "completed" },
      archivedAt: CREATED,
      trashed: true,
      updatedFrom: { title: "old" },
    });
    expect(mapLinearWebhookToWatchSignals(payload, IDENTIFIER)).toEqual([
      signal("linear.issue_updated", 10),
    ]);
  });

  it.each(["completed", "canceled"])(
    "keeps an update without updatedFrom on a %s issue nonterminal",
    (type) => {
      expect(
        mapLinearWebhookToWatchSignals(issue({ state: { type } }), IDENTIFIER),
      ).toEqual([signal("linear.issue_updated", 10)]);
    },
  );

  it.each([
    { ...comment(), actor: { id: BOT_USER_ID } },
    comment({ user: { id: BOT_USER_ID } }),
    comment({ userId: BOT_USER_ID }),
    comment({ botActor: { id: BOT_USER_ID } }),
    comment({ botActor: BOT_USER_ID }),
    { ...issue(), actor: { id: BOT_USER_ID } },
  ])("suppresses nonterminal bot activity", (payload) => {
    expect(
      mapLinearWebhookToWatchSignals(payload, IDENTIFIER, {
        botUserId: BOT_USER_ID,
      }),
    ).toEqual([]);
  });

  it("relays a human update to an issue the bot created", () => {
    const payload = {
      ...issue({ botActor: BOT_USER_ID }),
      actor: { id: "human-user" },
    };
    expect(
      mapLinearWebhookToWatchSignals(payload, IDENTIFIER, {
        botUserId: BOT_USER_ID,
      }),
    ).toEqual([signal("linear.issue_updated", 10)]);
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
    ...["/example#comment-1", "#comment-1", "?focus=true", ""].map((suffix) => ({
      ...comment(),
      url: `https://linear.app/acme/issue/ENG-123${suffix}`,
    })),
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

  it("evicts the least recently used identifier and expires entries by TTL", async () => {
    const lookup = mock(async () => IDENTIFIER);
    const cache = createIssueIdentifierCache(lookup, noopLogger, 2);
    cache.prime(ISSUE_ID, IDENTIFIER);
    cache.prime("another-issue", "ENG-456");
    expect(await cache.resolve(ISSUE_ID)).toBe(IDENTIFIER);
    cache.prime("new-issue", "ENG-789");
    expect(cache.peek(ISSUE_ID)).toBe(IDENTIFIER);
    expect(cache.peek("another-issue")).toBeUndefined();
    expect(lookup).not.toHaveBeenCalled();

    const expiring = createIssueIdentifierCache(lookup, noopLogger, 2, 10);
    expiring.prime(ISSUE_ID, "OLD-123");
    await Bun.sleep(20);
    expect(expiring.peek(ISSUE_ID)).toBeUndefined();
    expect(await expiring.resolve(ISSUE_ID)).toBe(IDENTIFIER);
    expect(lookup).toHaveBeenCalledWith(ISSUE_ID);
  });

  it("coalesces concurrent lookups and keeps an identifier primed during lookup", async () => {
    const result = Promise.withResolvers<string>();
    const lookup = mock(() => result.promise);
    const cache = createIssueIdentifierCache(lookup);
    const first = cache.resolve(ISSUE_ID);
    const second = cache.resolve(ISSUE_ID);
    expect(second).toBe(first);
    await Promise.resolve();
    expect(lookup).toHaveBeenCalledTimes(1);
    cache.prime(ISSUE_ID, IDENTIFIER);
    result.resolve("OLD-123");
    expect(await Promise.all([first, second])).toEqual([IDENTIFIER, IDENTIFIER]);
    expect(cache.peek(ISSUE_ID)).toBe(IDENTIFIER);
  });

  it("logs a miss or lookup failure and allows later requests to resolve", async () => {
    const warn = mock(noopLogger.warn);
    const rawRequest = mock()
      .mockResolvedValueOnce({ data: { issue: null } })
      .mockImplementationOnce(() => new Promise(() => {}))
      .mockResolvedValueOnce({ data: { issue: { identifier: IDENTIFIER } } });
    const lookup = mock((id: string) =>
      resolveLinearIssueIdentifier({ client: { rawRequest } }, id, 20),
    );
    const { config, fetch } = recordingRelay(lookup);
    config.issueIdentifiers = createIssueIdentifierCache(lookup, {
      ...noopLogger,
      warn,
    });
    const raw = JSON.stringify(comment());
    expect(await relayLinearWatchSignals(raw, config)).toBe(0);
    expect(await relayLinearWatchSignals(raw, config)).toBe(0);
    expect(await relayLinearWatchSignals(raw, config)).toBe(1);
    expect(warn.mock.calls).toEqual([
      ["linearbot_watch_issue_identifier_missing", { issue_id: ISSUE_ID }],
      ["linearbot_watch_issue_identifier_lookup_failed", { issue_id: ISSUE_ID }],
    ]);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it("relays canonical and distinct historical identifiers on a team move", async () => {
    const { config, fetch, lookup, relay } = recordingRelay();
    config.issueIdentifiers.prime(ISSUE_ID, "OLD-123");
    expect(
      await relay({
        ...issue({
          previousIdentifiers: ["older-7", "OLDER-7", IDENTIFIER, "bad input"],
        }),
        updatedFrom: { teamId: "previous-team", stateId: "previous-state" },
      }),
    ).toBe(3);
    expect(config.issueIdentifiers.peek(ISSUE_ID)).toBe(IDENTIFIER);
    expect(lookup).not.toHaveBeenCalled();
    const posted = fetch.mock.calls.map(([, init]) =>
      JSON.parse(String(init?.body)),
    );
    expect(posted).toEqual([
      {
        ...signal("linear.status_changed", 5),
        kinds: ["linear.status_changed", "linear.issue_updated"],
      },
      {
        ...signal("linear.issue_updated", 10),
        resource_key: "linear:issue:older-7",
      },
      {
        ...signal("linear.issue_updated", 10),
        resource_key: "linear:issue:old-123",
      },
    ]);
  });

  it("refreshes a cached alias when the webhook omits the canonical identifier", async () => {
    const { config, fetch, lookup, relay } = recordingRelay();
    config.issueIdentifiers.prime(ISSUE_ID, "OLD-123");
    expect(
      await relay({
        ...issue({ identifier: undefined, previousIdentifiers: ["OLD-123"] }),
        updatedFrom: { title: "old title" },
      }),
    ).toBe(2);
    expect(lookup.mock.calls).toEqual([[ISSUE_ID]]);
    const posted = fetch.mock.calls.map(([, init]) =>
      JSON.parse(String(init?.body)),
    );
    expect(posted).toEqual([
      signal("linear.issue_updated", 10),
      {
        ...signal("linear.issue_updated", 10),
        resource_key: "linear:issue:old-123",
      },
    ]);
  });

  it("relays explicit historical identifiers even when the canonical lookup fails", async () => {
    const lookup = mock(async () => {
      throw new Error("lookup unavailable");
    });
    const { fetch, relay } = recordingRelay(lookup);
    expect(
      await relay(
        issue({ identifier: undefined, previousIdentifiers: ["OLD-123"] }),
      ),
    ).toBe(1);
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({
      ...signal("linear.issue_updated", 10),
      resource_key: "linear:issue:old-123",
    });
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
    const { app, chat } = createLinearbot({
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
    const tasks: Promise<unknown>[] = [];
    const post = (payload: unknown, signed = true) => {
      const body = JSON.stringify(payload);
      const headers: Record<string, string> = {
        "content-type": "application/json",
      };
      if (signed) {
        headers["linear-signature"] = createHmac("sha256", WEBHOOK_SECRET)
          .update(body)
          .digest("hex");
      }
      return app.request(
        "/api/webhooks/linear",
        { method: "POST", headers, body },
        undefined,
        {
          waitUntil: (task) => tasks.push(task),
          passThroughOnException() {},
          props: {},
        },
      );
    };
    return { chat, drain: () => Promise.all(tasks.splice(0)), post, tasks };
  }

  it("rejects unsigned requests before resolving or relaying", async () => {
    const { fetch, lookup } = recordingRelay();
    const { post, tasks } = webhook(fetch, {
      watchResolveIssueIdentifier: lookup,
    });
    expect((await post(comment(), false)).status).toBe(401);
    expect(tasks).toHaveLength(0);
    expect(lookup).not.toHaveBeenCalled();
    expect(fetch).not.toHaveBeenCalled();
  });

  it("relays a bot-authored removal outside the awaited session handoff", async () => {
    const { fetch } = recordingRelay();
    const { drain, post } = webhook(fetch);
    expect(
      (await post({ ...issue({}, "remove"), actor: { id: BOT_USER_ID } }))
        .status,
    ).toBe(200);
    await drain();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({
      ...signal("linear.issue_closed", 0),
      terminal: true,
    });
  });

  it("uses the adapter's GraphQL client and refreshes a rejected OAuth token", async () => {
    const { fetch } = recordingRelay();
    const { drain, post } = webhook(fetch, {
      linearClientCredentials: {
        clientId: "client-id",
        clientSecret: "client-secret",
      },
      linearOAuthTokenUrl: new URL("oauth/token", linearApi.url).toString(),
    });
    expect((await post(comment())).status).toBe(200);
    await drain();
    expect((await post(comment())).status).toBe(200);
    await drain();
    expect(tokensMinted).toBe(2);
    expect(lookupRequests).toEqual([
      { issueId: ISSUE_ID, authorization: "Bearer minted-1" },
      { issueId: ISSUE_ID, authorization: "Bearer minted-2" },
    ]);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("filters the initialized adapter's bot id for nonterminal signals", async () => {
    const { fetch } = recordingRelay();
    const { drain, post } = webhook(fetch);
    expect(
      (
        await post(
          comment({ userId: BOT_USER_ID, issue: { identifier: IDENTIFIER } }),
        )
      ).status,
    ).toBe(200);
    await drain();
    expect(fetch).not.toHaveBeenCalled();
  });

  it("acknowledges before a lookup or watch POST completes and registers the relay with waitUntil", async () => {
    const { fetch } = recordingRelay();
    const identifier = Promise.withResolvers<string>();
    const relayStarted = Promise.withResolvers<void>();
    const relayResponse = Promise.withResolvers<Response>();
    fetch.mockImplementation(async () => {
      relayStarted.resolve();
      return relayResponse.promise;
    });
    const lookup = mock(() => identifier.promise);
    const { drain, post, tasks } = webhook(fetch, {
      watchResolveIssueIdentifier: lookup,
    });
    expect((await post(comment())).status).toBe(200);
    expect(tasks).toHaveLength(1);
    expect(lookup).toHaveBeenCalledTimes(1);
    expect(fetch).not.toHaveBeenCalled();
    identifier.resolve(IDENTIFIER);
    await relayStarted.promise;
    relayResponse.resolve(new Response(null, { status: 204 }));
    await drain();
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it.each([400, 401, 403, 404, 422])(
    "drops HTTP %d with a warning and no retry",
    async (status) => {
      const { fetch } = recordingRelay();
      const warn = mock(noopLogger.warn);
      fetch.mockImplementation(async () => new Response(null, { status }));
      const { drain, post } = webhook(fetch, { logger: { ...noopLogger, warn } });
      expect((await post(issue({}, "remove"))).status).toBe(200);
      await drain();
      expect(fetch).toHaveBeenCalledTimes(1);
      expect(warn).toHaveBeenCalledWith("linearbot_watch_signal_relay_rejected", {
        status,
      });
    },
  );

  it.each([429, 500, 503])(
    "retries HTTP %d once in the background",
    async (status) => {
      const { fetch } = recordingRelay();
      fetch.mockResolvedValueOnce(new Response(null, { status }));
      const { drain, post } = webhook(fetch);
      expect((await post(issue({}, "remove"))).status).toBe(200);
      await drain();
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(fetch.mock.calls[0]?.[1]?.signal).not.toBe(
        fetch.mock.calls[1]?.[1]?.signal,
      );
    },
  );

  it("keeps a successful native comment handoff when the watch transport fails twice", async () => {
    const threadKey = `linear:${ISSUE_ID}:s:session-1`;
    const postedSignals: WatchSignalPayload[] = [];
    const warn = mock(noopLogger.warn);
    const fetch = mock(async (url: RequestInfo | URL, init?: RequestInit) => {
      const path = new URL(String(url)).pathname;
      if (path === "/api/internal/watch/signals") {
        postedSignals.push(JSON.parse(String(init?.body)));
        throw new Error("transport failure");
      }
      return Response.json({});
    });
    const { chat, drain, post } = webhook(fetch, {
      agentSessions: true,
      logger: { ...noopLogger, warn },
    });
    await chat.initialize();
    await chat.thread(`linear:${ISSUE_ID}`).setState({
      issueSessions: [{ threadKey }],
    });
    const payload = comment({
      id: "human-comment",
      body: "Follow-up for the agent",
      user: { id: "human", name: "Human" },
      issue: { identifier: IDENTIFIER },
    });
    expect((await post(payload)).status).toBe(200);
    const paths = fetch.mock.calls.map(([url]) => new URL(String(url)).pathname);
    expect(paths).toContain(`/api/session/${encodeURIComponent(threadKey)}/messages`);
    await drain();
    const expected = {
      ...signal("linear.comment", 5, CREATED),
      origin_thread_key: threadKey,
    };
    expect(postedSignals).toEqual([expected, expected]);
    expect(warn).toHaveBeenCalledWith("linearbot_watch_signal_relay_failed", {
      status: undefined,
    });
  });

  it("carries the issue-level origin on native assignment redelivery", async () => {
    const { fetch } = recordingRelay();
    const { chat, drain, post } = webhook(fetch);
    await chat.initialize();
    const threadKey = `linear:${ISSUE_ID}`;
    await chat.thread(threadKey).setState({ lastAssignmentTrigger: UPDATED });
    const payload = {
      ...issue({ assigneeId: BOT_USER_ID }),
      updatedFrom: { assigneeId: "old-assignee" },
    };
    expect((await post(payload)).status).toBe(200);
    await drain();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetch.mock.calls[0]?.[1]?.body))).toEqual({
      ...signal("linear.assignee_changed", 5),
      origin_thread_key: threadKey,
    });
  });

  it("skips watch relays when disabled", async () => {
    const { fetch, lookup } = recordingRelay();
    const { drain, post } = webhook(fetch, {
      watchSignals: false,
      watchResolveIssueIdentifier: lookup,
    });
    expect((await post(comment())).status).toBe(200);
    expect((await post(issue({}, "remove"))).status).toBe(200);
    await drain();
    expect(lookup).not.toHaveBeenCalled();
    expect(fetch).not.toHaveBeenCalled();
  });
});
