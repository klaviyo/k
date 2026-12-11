import { describe, expect, test } from "bun:test";
import {
  buildWebhookShapeLog,
  summarizeJsonShape,
} from "../src/index";

describe("summarizeJsonShape", () => {
  test("replaces all primitive values with type tags and never leaks PII", () => {
    const shape = summarizeJsonShape({
      action: "prompted",
      type: "AgentSessionEvent",
      webhookTimestamp: 1733928600,
      verified: true,
      empty: "   ",
      avatar: null,
      tags: ["secret-tag-1", "secret-tag-2"],
      emptyTags: [],
      user: {
        id: "user-uuid-123",
        name: "Ada Lovelace",
        email: "ada@example.com",
        url: "https://linear.app/acme/profiles/ada",
      },
    });

    expect(shape).toEqual({
      action: "string",
      avatar: "null",
      empty: "empty_string",
      emptyTags: [],
      tags: { $array_len: 2, $sample: "string" },
      type: "string",
      user: {
        email: "string",
        id: "string",
        name: "string",
        url: "string",
      },
      verified: "boolean",
      webhookTimestamp: "number",
    });

    const json = JSON.stringify(shape);
    expect(json).not.toContain("ada@example.com");
    expect(json).not.toContain("Ada Lovelace");
    expect(json).not.toContain("user-uuid-123");
    expect(json).not.toContain("secret-tag");
    expect(json).not.toContain("1733928600");
  });

  test("bounds recursion depth and key count", () => {
    const deep = { a: { b: { c: { d: { e: "deep-secret" } } } } };
    expect(summarizeJsonShape(deep, { maxDepth: 3 })).toEqual({
      a: { b: { c: "{...}" } },
    });

    const wide: Record<string, string> = {};
    for (let i = 0; i < 5; i++) wide[`k${i}`] = `secret-${i}`;
    expect(summarizeJsonShape(wide, { maxKeys: 3 })).toEqual({
      k0: "string",
      k1: "string",
      k2: "string",
      $truncated_keys: 2,
    });
  });
});

describe("buildWebhookShapeLog", () => {
  test("summarizes JSON webhooks and keeps only safe event/action discriminators", () => {
    const record = buildWebhookShapeLog({
      platform: "linear",
      route: "/api/webhooks/linear",
      rawBody: JSON.stringify({
        type: "AgentSessionEvent",
        action: "prompted",
        agentActivity: {
          content: { body: "check my calendar" },
          user: { id: "u-1", email: "ada@example.com" },
        },
      }),
    });

    expect(record.platform).toBe("linear");
    expect(record.route).toBe("/api/webhooks/linear");
    expect(record.event_type).toBe("AgentSessionEvent");
    expect(record.action).toBe("prompted");
    expect(record.encoding).toBe("json");
    expect(record.shape).toEqual({
      action: "string",
      agentActivity: {
        content: { body: "string" },
        user: { email: "string", id: "string" },
      },
      type: "string",
    });
    expect(JSON.stringify(record)).not.toContain("ada@example.com");
    expect(JSON.stringify(record)).not.toContain("check my calendar");
  });

  test("summarizes Slack form-encoded interactive JSON payloads and plain slash commands without leaking values", () => {
    const interactive = buildWebhookShapeLog({
      platform: "slack",
      route: "/api/slack/actions",
      contentType: "application/x-www-form-urlencoded",
      rawBody: new URLSearchParams({
        payload: JSON.stringify({
          type: "block_actions",
          user: { id: "U123", username: "ada" },
          actions: [{ action_id: "approve_1", value: "secret-payload" }],
        }),
      }).toString(),
    });
    expect(interactive.encoding).toBe("form_json_payload");
    expect(interactive.event_type).toBe("block_actions");
    expect(interactive.shape).toEqual({
      actions: {
        $array_len: 1,
        $sample: { action_id: "string", value: "string" },
      },
      type: "string",
      user: { id: "string", username: "string" },
    });
    expect(JSON.stringify(interactive)).not.toContain("secret-payload");
    expect(JSON.stringify(interactive)).not.toContain("U123");

    const slash = buildWebhookShapeLog({
      platform: "slack",
      route: "/api/slack/commands",
      contentType: "application/x-www-form-urlencoded",
      rawBody: "token=xoxb-secret&command=%2Fask&text=private+question&channel_id=C1",
    });
    expect(slash.encoding).toBe("form");
    expect(slash.shape).toEqual({
      channel_id: "string",
      command: "string",
      text: "string",
      token: "string",
    });
    expect(JSON.stringify(slash)).not.toContain("xoxb-secret");
    expect(JSON.stringify(slash)).not.toContain("private");
  });

  test("drops unsafe non-identifier type/action strings", () => {
    const record = buildWebhookShapeLog({
      platform: "custom",
      rawBody: JSON.stringify({
        type: "ada@example.com",
        action: "hello world with spaces",
      }),
    });
    expect(record.event_type).toBeUndefined();
    expect(record.action).toBeUndefined();
    expect(JSON.stringify(record)).not.toContain("ada@example.com");
  });

  test("handles parsed payloads (Discord/Teams) and non-JSON/empty bodies", () => {
    const parsed = buildWebhookShapeLog({
      platform: "discord",
      eventType: "gateway_message",
      payload: { id: "123", author: { id: "u1", username: "ada" }, content: "hi" },
    });
    expect(parsed.encoding).toBe("json");
    expect(parsed.shape).toEqual({
      author: { id: "string", username: "string" },
      content: "string",
      id: "string",
    });

    const empty = buildWebhookShapeLog({ platform: "github", rawBody: "   " });
    expect(empty.encoding).toBe("empty");
    expect(empty.shape).toBeNull();

    const plain = buildWebhookShapeLog({ platform: "github", rawBody: "not json" });
    expect(plain.encoding).toBe("non_json");
    expect(plain.shape).toBeNull();
  });
});
