import { describe, expect, test } from "bun:test";
import { summarizeLinearWebhookShape } from "../src/webhook-shape";

describe("summarizeLinearWebhookShape", () => {
  test("extracts structural keys and email presence for AgentSessionEvent without leaking PII", () => {
    const raw = JSON.stringify({
      action: "prompted",
      type: "AgentSessionEvent",
      organizationId: "org-123",
      actor: {
        id: "user-1",
        type: "user",
        name: "Ada Lovelace",
        email: "ada@example.com",
      },
      agentSession: {
        id: "sess-1",
        issueId: "issue-1",
        creator: {
          id: "user-1",
          name: "Ada Lovelace",
          email: "ada@example.com",
        },
      },
      agentActivity: {
        id: "act-1",
        sourceCommentId: "cmt-1",
        content: { type: "prompt", body: "super secret calendar question" },
        user: {
          id: "user-1",
          name: "Ada Lovelace",
          url: "https://linear.app/acme/profiles/ada",
        },
      },
    });

    const summary = summarizeLinearWebhookShape(raw);
    expect(summary).toEqual({
      action: "prompted",
      actor_keys: ["email", "id", "name", "type"],
      actor_type: "user",
      activity_user_keys: ["id", "name", "url"],
      agent_activity_keys: ["content", "id", "sourceCommentId", "user"],
      agent_session_keys: ["creator", "id", "issueId"],
      creator_keys: ["email", "id", "name"],
      has_activity_user_email: false,
      has_actor_email: true,
      has_creator_email: true,
      top_level_keys: [
        "action",
        "actor",
        "agentActivity",
        "agentSession",
        "organizationId",
        "type",
      ],
      type: "AgentSessionEvent",
    });

    const serialized = JSON.stringify(summary);
    expect(serialized).not.toContain("ada@example.com");
    expect(serialized).not.toContain("Ada Lovelace");
    expect(serialized).not.toContain("super secret calendar question");
    expect(serialized).not.toContain("org-123");
    expect(serialized).not.toContain("user-1");
  });

  test("extracts structural keys for Comment and Issue webhooks", () => {
    const commentSummary = summarizeLinearWebhookShape(
      JSON.stringify({
        action: "create",
        type: "Comment",
        data: {
          id: "cmt-1",
          body: "private body",
          user: { id: "u-1", name: "Grace", email: "grace@example.com" },
        },
      }),
    );
    expect(commentSummary).toEqual({
      action: "create",
      data_keys: ["body", "id", "user"],
      data_user_keys: ["email", "id", "name"],
      has_data_user_email: true,
      top_level_keys: ["action", "data", "type"],
      type: "Comment",
    });

    const issueSummary = summarizeLinearWebhookShape(
      JSON.stringify({
        action: "update",
        type: "Issue",
        actor: { id: "auto-1", type: "integration" },
        data: { id: "iss-1", delegateId: "bot-1" },
        updatedFrom: { delegateId: null },
      }),
    );
    expect(issueSummary).toEqual({
      action: "update",
      actor_keys: ["id", "type"],
      actor_type: "integration",
      data_keys: ["delegateId", "id"],
      has_actor_email: false,
      top_level_keys: ["action", "actor", "data", "type", "updatedFrom"],
      type: "Issue",
      updated_from_keys: ["delegateId"],
    });
  });

  test("returns null for invalid JSON or non-object payloads", () => {
    expect(summarizeLinearWebhookShape("not json")).toBeNull();
    expect(summarizeLinearWebhookShape("[]")).toBeNull();
    expect(summarizeLinearWebhookShape("null")).toBeNull();
  });
});
