import { createHmac } from "node:crypto";
import { describe, expect, test } from "bun:test";
import { createMemoryState } from "@chat-adapter/state-memory";
import { drainBackgroundWork } from "../src/context";
import { hasLabel, mentionsHandle, sameLogin } from "../src/identity";
import { createGithubbot } from "../src/index";
import { handleIssueEvent, prHandOffInstruction } from "../src/issue-manager";
import {
  handleCiEvent,
  handlePullRequestEvent,
  isOwnedPr,
  type PrManagerContext,
} from "../src/pr-manager";
import { handleReviewRequest, isReviewTrigger } from "../src/review";
import type { GithubbotOptions } from "../src/types";

const quietLogger = { debug() {}, warn() {}, error() {}, info() {} };

function makeState() {
  const values = new Map<string, unknown>();
  return {
    values,
    async get(key: string) {
      return values.get(key);
    },
    async set(key: string, value: unknown) {
      values.set(key, value);
    },
    async setIfNotExists(key: string, value: unknown) {
      if (values.has(key)) return false;
      values.set(key, value);
      return true;
    },
    async delete(key: string) {
      values.delete(key);
    },
  };
}

/** An octokit that counts every REST call, so tests can assert "no API call". */
function countingOctokit(overrides: Record<string, Record<string, unknown>> = {}) {
  const calls: string[] = [];
  const rest = new Proxy(
    {},
    {
      get(_target, namespace: string) {
        return new Proxy(
          {},
          {
            get(_t, method: string) {
              return async (...args: unknown[]) => {
                calls.push(`${namespace}.${method}`);
                const impl = overrides[namespace]?.[method];
                if (typeof impl === "function") return impl(...args);
                return { data: {} };
              };
            },
          },
        );
      },
    },
  );
  return { calls, octokit: { rest, graphql: async () => ({}) } };
}

function appCtx(
  octokit: unknown,
  options: Partial<GithubbotOptions> = {},
): PrManagerContext {
  return {
    mentionHandle: "k",
    octokit,
    options: {
      apiUrl: "http://localhost",
      logger: quietLogger,
      reviewLabel: "agent-k:review",
      workLabel: "agent-k",
      ...options,
    },
    state: makeState(),
    userName: "klaviyo-k[bot]",
  } as unknown as PrManagerContext;
}

describe("mentionsHandle", () => {
  test("matches a standalone handle, case-insensitively", () => {
    expect(mentionsHandle("@k fix the failing test", "k")).toBe(true);
    expect(mentionsHandle("hey @K, can you look?", "k")).toBe(true);
    expect(mentionsHandle("thanks @k.", "k")).toBe(true);
    expect(mentionsHandle("first line\n@k second", "k")).toBe(true);
    expect(mentionsHandle("(@k)", "k")).toBe(true);
  });

  test("ignores longer names, addresses, paths and doubled @", () => {
    expect(mentionsHandle("cc @k-team", "k")).toBe(false);
    expect(mentionsHandle("cc @kyle", "k")).toBe(false);
    expect(mentionsHandle("cc @k_2", "k")).toBe(false);
    expect(mentionsHandle("mail foo@k.com", "k")).toBe(false);
    expect(mentionsHandle("see org/@k", "k")).toBe(false);
    expect(mentionsHandle("@@k", "k")).toBe(false);
    expect(mentionsHandle("no mention", "k")).toBe(false);
  });

  test("ignores a handle quoted in code", () => {
    expect(mentionsHandle("run `@k deploy` to try it", "k")).toBe(false);
    expect(mentionsHandle("```\n@k please\n```", "k")).toBe(false);
    expect(mentionsHandle("~~~ts\nconst x = '@k';\n~~~", "k")).toBe(false);
    expect(mentionsHandle("```\nquoted @k\n```\n@k for real", "k")).toBe(true);
  });
});

describe("sameLogin / hasLabel", () => {
  test("compare case-insensitively and reject missing values", () => {
    expect(sameLogin("Klaviyo-K[bot]", "klaviyo-k[bot]")).toBe(true);
    expect(sameLogin(undefined, "klaviyo-k[bot]")).toBe(false);
    expect(hasLabel(["bug", "Agent-K"], "agent-k")).toBe(true);
    expect(hasLabel(["agent-k"], undefined)).toBe(false);
  });
});

describe("isOwnedPr", () => {
  test("a PR carrying the work label is owned, without assignment", () => {
    expect(
      isOwnedPr({
        assignees: [],
        labels: ["Agent-K"],
        userName: "klaviyo-k[bot]",
        workLabel: "agent-k",
      }),
    ).toBe(true);
    expect(
      isOwnedPr({
        assignees: [],
        labels: ["agent-k"],
        userName: "klaviyo-k[bot]",
      }),
    ).toBe(false);
  });
});

describe("rate-limit guards", () => {
  test("a PR event for an unowned PR makes no API call", async () => {
    const { calls, octokit } = countingOctokit();
    await handlePullRequestEvent(
      appCtx(octokit),
      JSON.stringify({
        action: "synchronize",
        repository: { full_name: "org/repo" },
        pull_request: { number: 9, assignees: [{ login: "someone" }], labels: [] },
      }),
    );
    expect(calls).toEqual([]);
  });

  test("a default-branch CI run with no PRs makes no API call", async () => {
    const { calls, octokit } = countingOctokit();
    await handleCiEvent(
      appCtx(octokit),
      "check_suite",
      JSON.stringify({
        action: "completed",
        repository: { full_name: "org/repo", default_branch: "master" },
        check_suite: { head_sha: "abc", head_branch: "master", pull_requests: [] },
      }),
    );
    await handleCiEvent(
      appCtx(octokit),
      "check_run",
      JSON.stringify({
        action: "completed",
        repository: { full_name: "org/repo", default_branch: "master" },
        check_run: {
          head_sha: "abc",
          check_suite: { head_branch: "master" },
          pull_requests: [],
        },
      }),
    );
    expect(calls).toEqual([]);
  });

  test("a feature-branch CI run with no PRs still looks them up", async () => {
    const { calls, octokit } = countingOctokit({
      repos: { listPullRequestsAssociatedWithCommit: async () => ({ data: [] }) },
    });
    await handleCiEvent(
      appCtx(octokit),
      "check_suite",
      JSON.stringify({
        action: "completed",
        repository: { full_name: "org/repo", default_branch: "master" },
        check_suite: { head_sha: "abc", head_branch: "feature", pull_requests: [] },
      }),
    );
    expect(calls).toEqual(["repos.listPullRequestsAssociatedWithCommit"]);
  });

  test("CI for a PR already seen as unowned makes no API call", async () => {
    const { calls, octokit } = countingOctokit();
    const ctx = appCtx(octokit);
    // The PR's own lifecycle event records that the bot doesn't own it.
    await handlePullRequestEvent(
      ctx,
      JSON.stringify({
        action: "opened",
        repository: { full_name: "org/repo" },
        pull_request: { number: 9, assignees: [], labels: [] },
      }),
    );
    await handleCiEvent(
      ctx,
      "check_suite",
      JSON.stringify({
        action: "completed",
        repository: { full_name: "org/repo", default_branch: "master" },
        check_suite: { head_sha: "abc", head_branch: "feature", pull_requests: [{ number: 9 }] },
      }),
    );
    expect(calls).toEqual([]);
  });

  test("an App ignores team review requests without asking GitHub", () => {
    const { calls, octokit } = countingOctokit();
    const ctx = appCtx(octokit);
    const work = handleReviewRequest(
      JSON.stringify({
        action: "review_requested",
        repository: { full_name: "org/repo" },
        pull_request: { number: 9 },
        requested_team: { slug: "platform" },
      }),
      {
        botUserName: ctx.userName,
        deliveryId: "d1",
        octokit: ctx.octokit,
        options: ctx.options,
        state: ctx.state,
      },
    );
    expect(work).toBeNull();
    expect(calls).toEqual([]);
  });
});

describe("label triggers", () => {
  const labeled = (name: string, extra: Record<string, unknown> = {}) =>
    JSON.stringify({
      action: "labeled",
      label: { name },
      repository: { full_name: "org/repo" },
      sender: { login: "alice" },
      ...extra,
    });

  test("the review label is a review trigger; other labels are not", () => {
    const options = { reviewLabel: "agent-k:review" } as GithubbotOptions;
    expect(isReviewTrigger(labeled("Agent-K:Review"), options)).toBe(true);
    expect(isReviewTrigger(labeled("bug"), options)).toBe(false);
    expect(isReviewTrigger(labeled("agent-k:review"), {} as GithubbotOptions)).toBe(false);
    expect(
      isReviewTrigger(JSON.stringify({ action: "review_requested" }), options),
    ).toBe(true);
  });

  test("the review label starts a review", async () => {
    const { octokit } = countingOctokit();
    const ctx = appCtx(octokit, {
      // Non-retryable so the backgrounded turn settles off the network.
      fetch: () => Promise.resolve(new Response("no", { status: 400 })),
    });
    const work = handleReviewRequest(
      labeled("agent-k:review", { pull_request: { number: 9, title: "T" } }),
      {
        botUserName: ctx.userName,
        deliveryId: "d2",
        octokit: ctx.octokit,
        options: ctx.options,
        state: ctx.state,
      },
    );
    expect(work).not.toBeNull();
    await work;
    await drainBackgroundWork(1_000);
  });

  test("the work label starts issue work; other labels and no label setting do not", async () => {
    const { octokit } = countingOctokit();
    const issue = { number: 3, state: "open", title: "Fix it", assignees: [] };
    const ctx = appCtx(octokit, {
      fetch: () => Promise.resolve(new Response("no", { status: 400 })),
    });
    expect(handleIssueEvent(ctx, labeled("bug", { issue }), "d3")).toBeNull();
    expect(
      handleIssueEvent(appCtx(octokit, { workLabel: undefined }), labeled("agent-k", { issue }), "d4"),
    ).toBeNull();
    const work = handleIssueEvent(ctx, labeled("agent-k", { issue }), "d5");
    expect(work).not.toBeNull();
    await work;
    await drainBackgroundWork(1_000);
  });

  test("issue work tells the agent how to hand its PR back to itself", () => {
    expect(prHandOffInstruction(appCtx({}))).toContain("`agent-k` label");
    expect(
      prHandOffInstruction(appCtx({}, { workLabel: undefined })),
    ).toContain("@klaviyo-k[bot]");
  });
});

describe("watch-signal relay refused by api-rs", () => {
  test("a 4xx is logged and the webhook still succeeds", async () => {
    const secret = "test-webhook-secret";
    const warnings: string[] = [];
    const { app } = createGithubbot({
      apiUrl: "http://api.test",
      apiKey: "githubbot-secret",
      botUserId: "99",
      userName: "klaviyo-k[bot]",
      mentionHandle: "k",
      token: "ghp_test",
      webhookSecret: secret,
      state: createMemoryState(),
      connectStateOnStart: false,
      watchSignals: true,
      logger: { ...quietLogger, warn: (message: string) => warnings.push(message) } as never,
      fetch: async () => new Response("", { status: 404 }),
    });
    const body = JSON.stringify({
      action: "completed",
      repository: { full_name: "org/repo", default_branch: "master" },
      check_suite: {
        head_sha: "abc",
        head_branch: "master",
        conclusion: "failure",
        pull_requests: [],
      },
    });
    const res = await app.request("/api/webhooks/github", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-github-event": "check_suite",
        "x-github-delivery": "del-404",
        "x-hub-signature-256": `sha256=${createHmac("sha256", secret).update(body, "utf8").digest("hex")}`,
      },
      body,
    });
    expect(res.status).toBe(200);
    expect(warnings).toContain("githubbot_watch_signal_relay_failed");
  });
});

describe("comment mentions", () => {
  test("@k starts a turn; @k-team, which the SDK also flags, does not", async () => {
    const secret = "test-webhook-secret";
    const sessionCalls: string[] = [];
    const { app } = createGithubbot({
      apiUrl: "http://api.test",
      apiKey: "githubbot-secret",
      botUserId: "99",
      userName: "klaviyo-k[bot]",
      mentionHandle: "k",
      token: "ghp_test",
      // Never reach real GitHub: the adapter's reactions and replies fail fast here.
      githubApiUrl: "http://127.0.0.1:9",
      webhookSecret: secret,
      state: createMemoryState(),
      watchSignals: false,
      allowedAuthorAssociations: ["*"],
      logger: quietLogger as never,
      fetch: async (input) => {
        sessionCalls.push(String(input));
        return new Response("no", { status: 400 });
      },
    });
    const send = async (text: string, id: number) => {
      const body = JSON.stringify({
        action: "created",
        repository: { full_name: "org/repo", name: "repo", owner: { login: "org" } },
        issue: { number: 3, title: "T", body: "", user: { login: "alice", id: 1 } },
        comment: {
          id,
          body: text,
          user: { login: "alice", id: 1, type: "User" },
          author_association: "MEMBER",
          created_at: "2026-12-10T00:00:00Z",
          html_url: `https://github.com/org/repo/issues/3#issuecomment-${id}`,
        },
        sender: { login: "alice", id: 1 },
      });
      const res = await app.request("/api/webhooks/github", {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-github-event": "issue_comment",
          "x-github-delivery": `del-${id}`,
          "x-hub-signature-256": `sha256=${createHmac("sha256", secret).update(body, "utf8").digest("hex")}`,
        },
        body,
      });
      expect(res.status).toBe(200);
      await drainBackgroundWork(2_000);
    };

    await send("cc @k-team for visibility", 501);
    expect(sessionCalls.filter((u) => u.startsWith("http://api.test"))).toEqual([]);

    await send("@k what does this do?", 502);
    const started = () => sessionCalls.some((u) => u.startsWith("http://api.test/api/session"));
    for (let i = 0; i < 100 && !started(); i++) await new Promise((r) => setTimeout(r, 20));
    expect(started()).toBe(true);
  });
});
