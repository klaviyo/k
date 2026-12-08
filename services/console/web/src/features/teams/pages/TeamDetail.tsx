import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "react-router";

import { useSession } from "@/app/session";
import { ErrorAlert } from "@/components/alerts";
import { BackLink } from "@/components/back-link";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { LocalTime } from "@/components/local-time";
import { PageHeader } from "@/components/page-header";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { errorMessage } from "@/lib/api";
import { useSubmit } from "@/lib/use-submit";

import { addTeamMember, deleteTeam, removeTeamMember, updateTeam, useTeam, type TeamDetail as Team } from "../api";
import { TeamForm } from "../sections/TeamForm";

export default function TeamDetailPage() {
  const { id = "" } = useParams();
  return <TeamDetail key={id} id={id} />;
}

function TeamDetail({ id }: { id: string }) {
  const me = useSession();
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { data: team } = useTeam(id);
  const [editing, setEditing] = useState(false);
  const remove = useSubmit(() => deleteTeam(qc, id));

  return (
    <div className="space-y-6">
      <BackLink to="/console/teams">Teams</BackLink>
      <PageHeader
        title={team.name}
        subtitle={<span className="font-mono">{team.slug}</span>}
        actions={me.acting_admin && (
          <>
            <Button variant="secondary" onClick={() => setEditing(true)}>Edit team</Button>
            <ConfirmDialog
              trigger={
                <Button
                  variant="destructive"
                  disabled={team.roles.length > 0}
                  title={team.roles.length > 0 ? "Reassign or delete this team's roles first." : undefined}
                >
                  Delete team
                </Button>
              }
              title={`Delete ${team.name}?`}
              description="This removes the team and its member roster."
              confirmLabel="Delete team"
              onConfirm={async () => {
                try {
                  await remove.run();
                  navigate("/console/teams");
                } catch {
                  // The page displays the API error below.
                }
              }}
            />
          </>
        )}
      />
      {remove.error ? <ErrorAlert>{errorMessage(remove.error)}</ErrorAlert> : null}
      {editing && me.acting_admin ? (
        <Card className="p-6">
          <TeamForm
            team={team}
            onCancel={() => setEditing(false)}
            onSubmit={async (data) => {
              await updateTeam(qc, id, data);
              setEditing(false);
            }}
          />
        </Card>
      ) : team.description && <p className="whitespace-pre-wrap text-sm">{team.description}</p>}

      <Members team={team} admin={me.acting_admin} />
      <Card className="space-y-4 p-6">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-base font-semibold">Roles</h2>
          {me.acting_admin && (
            <Button asChild size="sm">
              <Link to={`/console/my-roles/new?team=${encodeURIComponent(id)}`}>New Role</Link>
            </Button>
          )}
        </div>
        {team.roles.length === 0 ? (
          <p className="text-sm text-muted-foreground">No roles yet.</p>
        ) : (
          <ul className="divide-y rounded-md border">
            {team.roles.map((role) => (
              <li key={role.id} className="flex flex-wrap items-center gap-3 px-3 py-2 text-sm">
                <div className="min-w-0 flex-1">
                  <Link to={`/console/my-roles/${role.id}`} className="font-medium text-primary hover:underline">
                    {role.name ?? role.id}
                  </Link>
                  {role.description && <p className="text-xs text-muted-foreground">{role.description}</p>}
                </div>
                {(role.harness || role.model || role.reasoning_effort) && (
                  <div className="flex items-center gap-1.5 font-mono text-xs text-muted-foreground">
                    {role.harness && <span>{role.harness}</span>}
                    {role.model && <span>{role.model}</span>}
                    {role.reasoning_effort && <Badge variant="outline">{role.reasoning_effort}</Badge>}
                  </div>
                )}
                <div className="flex items-center gap-2 text-xs text-muted-foreground tabular-nums">
                  <span>{role.skill_count} {role.skill_count === 1 ? "skill" : "skills"}</span>
                  <span>·</span>
                  <span>{role.binding_count} {role.binding_count === 1 ? "binding" : "bindings"}</span>
                </div>
              </li>
            ))}
          </ul>
        )}
      </Card>
    </div>
  );
}

function Members({ team, admin }: { team: Team; admin: boolean }) {
  const qc = useQueryClient();
  const [email, setEmail] = useState("");
  const add = useSubmit((address: string) => addTeamMember(qc, team.id, address));
  const remove = useSubmit((id: string) => removeTeamMember(qc, team.id, id));

  return (
    <Card className="space-y-4 p-6">
      <h2 className="text-base font-semibold">Members</h2>
      {add.error ? <ErrorAlert>{errorMessage(add.error)}</ErrorAlert> : null}
      {remove.error ? <ErrorAlert>{errorMessage(remove.error)}</ErrorAlert> : null}
      {team.members.length === 0 ? (
        <p className="text-sm text-muted-foreground">No members yet.</p>
      ) : (
        <ul className="divide-y rounded-md border">
          {team.members.map((member) => (
            <li key={member.user_id} className="flex flex-wrap items-center gap-3 px-3 py-2 text-sm">
              <div className="min-w-0 flex-1 break-all">
                {member.name && <p className="font-medium">{member.name}</p>}
                <span className={member.name ? "text-xs text-muted-foreground" : undefined}>{member.email}</span>
              </div>
              <LocalTime value={member.added_at} className="text-xs text-muted-foreground" />
              {admin && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={`Remove ${member.email}`}
                  disabled={remove.pending}
                  onClick={() => remove.run(member.user_id).catch(() => undefined)}
                >
                  Remove
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
      {admin && (
        <form
          className="flex max-w-lg flex-wrap items-center gap-2"
          onSubmit={async (event) => {
            event.preventDefault();
            try {
              await add.run(email.trim());
              setEmail("");
            } catch {
              // The section displays the API error above.
            }
          }}
        >
          <Input
            type="email"
            className="min-w-44 flex-1"
            value={email}
            onChange={(event) => setEmail(event.target.value)}
            aria-label="Console user email"
            placeholder="teammate@example.com"
            required
          />
          <Button type="submit" variant="outline" disabled={add.pending || !email.trim()}>Add member</Button>
        </form>
      )}
    </Card>
  );
}
