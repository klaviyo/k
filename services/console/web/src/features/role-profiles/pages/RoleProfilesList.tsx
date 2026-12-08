import { Link } from "react-router";

import { useSession } from "@/app/session";
import { ErrorAlert } from "@/components/alerts";
import { DataTable, type Column } from "@/components/data-table";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { TeamBadge } from "@/features/teams/sections/TeamBadge";
import { errorMessage } from "@/lib/api";

import { useRoleProfileList, type RoleProfile } from "../api";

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
    id: "bindings",
    header: "Bindings",
    className: "w-24 text-right tabular-nums",
    cell: (role) => role.bindings.length,
  },
  {
    id: "team",
    header: "Team",
    cell: (role) => role.team ? <TeamBadge team={role.team} /> : <span className="text-muted-foreground">—</span>,
  },
  {
    id: "default",
    header: <span className="sr-only">Default</span>,
    className: "w-24",
    cell: (role) => role.assign_by_default && <Badge variant="secondary">Default</Badge>,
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
  const list = useRoleProfileList();
  const me = useSession();

  return (
    <div className="space-y-6">
      <PageHeader
        title="Roles"
        actions={me.acting_admin && (
          <Button asChild>
            <Link to="/console/my-roles/new">New Role</Link>
          </Button>
        )}
      />

      {list.isError ? (
        <ErrorAlert>{errorMessage(list.error)}</ErrorAlert>
      ) : (
        <DataTable
          columns={columns}
          rows={list.data ?? []}
          rowKey={(role) => role.id}
          loading={list.isLoading}
          empty="No roles."
        />
      )}
    </div>
  );
}
