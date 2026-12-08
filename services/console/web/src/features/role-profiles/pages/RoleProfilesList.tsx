import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "react-router";

import { ErrorAlert } from "@/components/alerts";
import { DataTable, type Column } from "@/components/data-table";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { errorMessage } from "@/lib/api";

import { createRoleProfile, useRoleProfileList, type RoleProfile } from "../api";

const linkClass = "text-primary hover:underline";

const columns: Column<RoleProfile>[] = [
  {
    id: "name",
    header: "Role",
    cell: (role) => (
      <div>
        <Link to={`/console/my-roles/${role.id}`} className={`font-medium ${linkClass}`}>
          {role.name || role.foreign_id || role.id}
        </Link>
        {role.description && (
          <div className="mt-0.5 line-clamp-1 text-xs text-muted-foreground">{role.description}</div>
        )}
      </div>
    ),
  },
  {
    id: "settings",
    header: "Runs with",
    className: "whitespace-nowrap",
    cell: (role) =>
      role.harness || role.model || role.reasoning_effort ? (
        <div className="flex items-center gap-1.5 font-mono text-xs">
          {role.harness && <span>{role.harness}</span>}
          {role.model && <span>{role.model}</span>}
          {role.reasoning_effort && <Badge variant="outline">{role.reasoning_effort}</Badge>}
        </div>
      ) : (
        <span className="text-xs text-muted-foreground">Defaults</span>
      ),
  },
  {
    id: "skills",
    header: "Skills",
    className: "w-20 text-right tabular-nums",
    cell: (role) => role.skills.length,
  },
  {
    id: "members",
    header: "Members",
    className: "w-24 text-right tabular-nums",
    cell: (role) => role.members.length,
  },
  {
    id: "default",
    header: <span className="sr-only">Default</span>,
    className: "w-24",
    cell: (role) =>
      role.assign_by_default ? (
        <Badge variant="secondary">Default</Badge>
      ) : role.member_managed ? null : (
        <Badge variant="outline">Admin-managed</Badge>
      ),
  },
];

export default function RoleProfilesListPage() {
  return (
    <RequireAccess allowed={(me) => me.user.status === "active"}>
      <RoleProfilesList />
    </RequireAccess>
  );
}

function RoleProfilesList() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const list = useRoleProfileList();
  const [name, setName] = useState("");
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function onCreate(event: React.FormEvent) {
    event.preventDefault();
    setCreating(true);
    setError(null);
    try {
      const role = await createRoleProfile(qc, { name });
      navigate(`/console/my-roles/${role.id}`);
    } catch (err) {
      setError(errorMessage(err));
      setCreating(false);
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title="Roles"
        subtitle="A role sets how the agent works for a team: its skills, model, repos and shared secrets. Add a Slack channel to a role and the agent uses it there."
      />

      <form onSubmit={onCreate} className="flex max-w-md items-center gap-2">
        <Input
          value={name}
          onChange={(event) => setName(event.target.value)}
          placeholder="New role name"
          aria-label="New role name"
          maxLength={120}
        />
        <Button type="submit" disabled={creating || !name.trim()}>
          Create role
        </Button>
      </form>

      {error && <ErrorAlert>{error}</ErrorAlert>}
      {list.isError && <ErrorAlert>{errorMessage(list.error)}</ErrorAlert>}

      <DataTable
        columns={columns}
        rows={list.data ?? []}
        rowKey={(role) => role.id}
        loading={list.isLoading}
        empty="You don't manage any roles yet. Create one, or ask a member of an existing role to add you."
      />
    </div>
  );
}
