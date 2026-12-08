import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import RoleProfileDetailPage from "@/features/role-profiles/pages/RoleProfileDetail";
import RoleSkillView from "@/features/role-profiles/pages/RoleSkillView";
import { TeamForm } from "@/features/teams/sections/TeamForm";
import { adminMe, apiResponse, mockApi, operatorMe, renderRoute } from "@/test/utils";

const roleProfileFixture = {
  id: "role_1",
  foreign_id: null,
  name: "Checkout",
  assign_by_default: false,
  team: { id: "team_1", slug: "checkout", name: "Checkout Team" },
  description: "Handles checkout alerts.",
  harness: "nanocode",
  model: "claude-opus-5-5",
  reasoning_effort: "high",
  repos: ["acme/checkout"],
  skills: [
    {
      id: "skl_1",
      name: "rollback",
      description: "How to roll back.",
      visibility: "private",
      always_apply: false,
      archived: false,
      owned: true,
    },
  ],
  bindings: [
    {
      principal_id: "prn_1",
      foreign_id: "slack-channel-c1",
      name: "Slack channel",
      kind: "slack_channel",
      slack_channel_id: "C012345678",
      slack_channel_name: "checkout-alerts",
    },
  ],
  created_by_email: "admin@example.com",
  created_at: "2026-12-08T18:00:00.000Z",
  updated_at: "2026-12-08T18:00:00.000Z",
};

const ownedSkillFixture = {
  id: "skl_1",
  name: "rollback",
  description: "How to roll back.",
  instructions: "# Rollback\n\nRevert the deploy.",
  lock_version: 1,
  updated_at: "2026-12-08T18:00:00.000Z",
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("TeamForm", () => {
  it("auto-derives slug from name and uses a valid Unicode-sets HTML5 pattern", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    renderRoute(<TeamForm onSubmit={onSubmit} onCancel={() => undefined} />, { path: "/console/teams/new" });

    const nameInput = screen.getByLabelText("Name");
    const slugInput = screen.getByLabelText("Slug") as HTMLInputElement;
    // Browsers compile HTML5 input patterns with the `v` flag.
    expect(() => new RegExp(`^(?:${slugInput.pattern})$`, "v")).not.toThrow();
    const re = new RegExp(`^(?:${slugInput.pattern})$`, "v");
    expect(re.test("ai-enablement-1")).toBe(true);
    expect(re.test("bad\\slash")).toBe(false);

    await user.type(nameInput, "AI Enablement!");
    expect(slugInput.value).toBe("ai-enablement");
  });
});

describe("RoleSkillView", () => {
  it("renders read-only instructions for team members without an Edit link, and shows Edit for admins", async () => {
    mockApi({
      "GET /api/v1/console/role_profiles/role_1": { data: roleProfileFixture },
      "GET /api/v1/console/role_profiles/role_1/skills/skl_1": { data: ownedSkillFixture },
    });

    const memberView = renderRoute(<RoleSkillView />, {
      path: "/console/my-roles/:id/skills/:skillId",
      url: "/console/my-roles/role_1/skills/skl_1",
      me: operatorMe({ nav: { ...operatorMe().nav, teams: true } }),
    });
    expect(await screen.findByText("Revert the deploy.")).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Edit skill" })).not.toBeInTheDocument();
    memberView.unmount();

    renderRoute(<RoleSkillView />, {
      path: "/console/my-roles/:id/skills/:skillId",
      url: "/console/my-roles/role_1/skills/skl_1",
      me: adminMe(),
    });
    expect(await screen.findByRole("link", { name: "Edit skill" })).toBeInTheDocument();
  });
});

describe("RoleProfileDetail", () => {
  it("renders read-only views for team members and shows an ErrorAlert when grants fail", async () => {
    const api = mockApi({
      "GET /api/v1/console/role_profiles/role_1": { data: roleProfileFixture },
      "GET /api/v1/console/role_profiles/role_1/grants": apiResponse(500, { error: { message: "grants unavailable" } }),
      "GET /api/v1/console/role_profiles/role_1/history": { data: [] },
    });

    renderRoute(<RoleProfileDetailPage />, {
      path: "/console/my-roles/:id",
      url: "/console/my-roles/role_1",
      me: operatorMe({ nav: { ...operatorMe().nav, teams: true } }),
    });

    expect(await screen.findByRole("heading", { name: "Checkout" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Save settings" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Delete role" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Import skill" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Bind channel" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Attach" })).not.toBeInTheDocument();
    expect(await screen.findByText("grants unavailable")).toBeInTheDocument();
    expect(await screen.findByText("No history yet.")).toBeInTheDocument();
    // Non-admins must not fetch admin-only attachable_secrets.
    expect(api.calls("GET /api/v1/console/role_profiles/attachable_secrets")).toHaveLength(0);
  });

  it("omits untouched team_id when saving a settings edit", async () => {
    const user = userEvent.setup();
    const api = mockApi({
      "GET /api/v1/console/role_profiles/role_1": { data: roleProfileFixture },
      "GET /api/v1/console/role_profiles/role_1/grants": { data: [] },
      "GET /api/v1/console/role_profiles/role_1/history": { data: [] },
      "GET /api/v1/console/role_profiles/attachable_secrets": { data: [] },
      "GET /api/v1/console/teams": {
        data: [
          {
            id: "team_1",
            slug: "checkout",
            name: "Checkout Team",
            description: null,
            member_count: 1,
            role_count: 1,
            created_at: "2026-12-08T18:00:00.000Z",
            updated_at: "2026-12-08T18:00:00.000Z",
          },
        ],
      },
      "PATCH /api/v1/console/role_profiles/role_1": {
        data: { ...roleProfileFixture, description: "Updated desc." },
      },
    });

    renderRoute(<RoleProfileDetailPage />, {
      path: "/console/my-roles/:id",
      url: "/console/my-roles/role_1",
      me: adminMe(),
    });

    const descInput = await screen.findByLabelText("Description");
    await user.clear(descInput);
    await user.type(descInput, "Updated desc.");
    await user.click(screen.getByRole("button", { name: "Save settings" }));

    await waitFor(() => expect(api.calls("PATCH /api/v1/console/role_profiles/role_1")).toHaveLength(1));
    const body = api.calls("PATCH /api/v1/console/role_profiles/role_1")[0]?.body as { data: Record<string, unknown> };
    expect(body.data).not.toHaveProperty("team_id");
    expect(body.data.description).toBe("Updated desc.");
  });
});
