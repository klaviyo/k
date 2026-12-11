import { describe, expect, test } from "bun:test";
import {
  postWatchSignals,
  WatchSignalRelayError,
  type InboundWatchSignal,
} from "../src/index";

const SAMPLE_SIGNAL: InboundWatchSignal = {
  kind: "slack.message",
  resource_key: "slack:thread:C123:1700000000.000100",
  cursor: "1700000000.000200",
};

describe("postWatchSignals", () => {
  test("posts signals with bearer auth and returns delivered count", async () => {
    const requests: Array<{ url: string; auth: string | null; body: unknown }> = [];
    const count = await postWatchSignals([SAMPLE_SIGNAL], {
      apiUrl: "http://api:8000",
      apiKey: "secret-key",
      fetch: async (input, init) => {
        const headers = new Headers(init?.headers);
        requests.push({
          url: String(input),
          auth: headers.get("authorization"),
          body: JSON.parse(String(init?.body)),
        });
        return new Response(JSON.stringify({ ok: true, matched_watches: 1 }), {
          status: 200,
        });
      },
    });

    expect(count).toBe(1);
    expect(requests).toEqual([
      {
        url: "http://api:8000/api/internal/watch/signals",
        auth: "Bearer secret-key",
        body: SAMPLE_SIGNAL,
      },
    ]);
  });

  test("ignores permanent 4xx client errors without retrying when ignoreClientErrors is true", async () => {
    let calls = 0;
    const seenErrors: number[] = [];
    const count = await postWatchSignals([SAMPLE_SIGNAL], {
      apiUrl: "http://api:8000/",
      retries: 2,
      retryDelayMs: 0,
      ignoreClientErrors: true,
      onClientError: ({ status }) => seenErrors.push(status),
      fetch: async () => {
        calls += 1;
        return new Response("bad request", { status: 422 });
      },
    });

    expect(count).toBe(0);
    expect(calls).toBe(1);
    expect(seenErrors).toEqual([422]);
  });

  test("retries transient 429/5xx and network failures up to retries", async () => {
    let calls = 0;
    const count = await postWatchSignals([SAMPLE_SIGNAL], {
      apiUrl: "http://api:8000",
      retries: 2,
      retryDelayMs: 0,
      fetch: async () => {
        calls += 1;
        if (calls === 1) throw new Error("ECONNRESET");
        if (calls === 2) return new Response("rate limited", { status: 429 });
        return new Response("{}", { status: 200 });
      },
    });

    expect(count).toBe(1);
    expect(calls).toBe(3);
  });

  test("throws WatchSignalRelayError with status 503 on exhausted 503", async () => {
    let thrown: unknown;
    try {
      await postWatchSignals([SAMPLE_SIGNAL], {
        apiUrl: "http://api:8000",
        retries: 1,
        retryDelayMs: 0,
        fetch: async () => new Response("unavailable", { status: 503 }),
      });
    } catch (error) {
      thrown = error;
    }

    expect(thrown).toBeInstanceOf(WatchSignalRelayError);
    expect((thrown as WatchSignalRelayError).status).toBe(503);
  });
});
