import { Suspense, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useParams } from "react-router";
import { toast } from "sonner";

import { ErrorAlert } from "@/components/alerts";
import { BackLink } from "@/components/back-link";
import { LocalTime } from "@/components/local-time";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useSession } from "@/app/session";
import { useSkillList } from "@/features/skills/api";
import { errorMessage } from "@/lib/api";

import {
  ROLE_HARNESSES,
  ROLE_REASONING_LEVELS,
  addRoleGrant,
  addRoleMember,
  removeRoleGrant,
  removeRoleMember,
  updateRoleProfile,
  useAttachableSecrets,
  useRoleGrants,
  useRoleHistory,
  useRoleProfile,
  type RoleMember,
  type RoleProfile,
  type RoleRevision,
} from "../api";

const DEFAULT_OPTION = "__default__";

export default function RoleProfileDetailPage() {
  const { id = "" } = useParams();
  return (
    <RequireAccess allowed={(me) => me.user.status === "active"}>
      <Suspense fallback={<div className="text-sm text-muted-foreground">Loading role...</div>}>
        <RoleProfileDetail key={id} id={id} />
      </Suspense>
    </RequireAccess>
  );
}

function RoleProfileDetail({ id }: { id: string }) {
  const { data: role } = useRoleProfile(id);
  const [error, setError] = useState<string | null>(null);

  /** Runs one write and shows its failure above the sections. */
  async function run(action: () => Promise<unknown>, done?: string) {
    setError(null);
    try {
      await action();
      if (done) toast.success(done);
      return true;
    } catch (err) {
      setError(errorMessage(err));
      return false;
    }
  }

  return (
    <div className="space-y-6">
      <BackLink to="/console/my-roles">Roles</BackLink>
      <PageHeader
        title={role.name || role.foreign_id || role.id}
        subtitle={
          role.assign_by_default
            ? "Default role: every principal has it, and only admins can change it."
            : role.member_managed
              ? `Created by ${role.created_by_email ?? "a removed user"}. Anyone added to this role can edit it.`
              : "Admin-managed role: holding it does not allow editing it."
        }
      />
      {error && <ErrorAlert>{error}</ErrorAlert>}
      <SettingsSection key={role.updated_at} role={role} run={run} />
      <SkillsSection role={role} run={run} />
      <MembersSection role={role} run={run} />
      <SecretsSection role={role} run={run} />
      <HistorySection id={role.id} />
    </div>
  );
}

type Run = (action: () => Promise<unknown>, done?: string) => Promise<boolean>;

function SettingsSection({ role, run }: { role: RoleProfile; run: Run }) {
  const qc = useQueryClient();
  const [name, setName] = useState(role.name ?? "");
  const [description, setDescription] = useState(role.description ?? "");
  const [harness, setHarness] = useState<string | null>(role.harness);
  const [model, setModel] = useState(role.model ?? "");
  const [reasoning, setReasoning] = useState<string | null>(role.reasoning_effort);
  const [repos, setRepos] = useState(role.repos.join("\n"));
  const [saving, setSaving] = useState(false);

  async function onSave(event: React.FormEvent) {
    event.preventDefault();
    setSaving(true);
    await run(
      () =>
        updateRoleProfile(qc, role.id, {
          name,
          description: description.trim() || null,
          harness,
          model: model.trim() || null,
          reasoning_effort: reasoning,
          repos: repos
            .split(/[\s,]+/)
            .map((repo) => repo.trim())
            .filter(Boolean),
        }),
      "Role saved.",
    );
    setSaving(false);
  }

  return (
    <Card className="p-6">
      <form onSubmit={onSave} className="space-y-4">
        <h2 className="text-base font-semibold">Settings</h2>
        <div className="grid gap-4 sm:grid-cols-2">
          <div className="space-y-1.5">
            <Label htmlFor="role-name">Name</Label>
            <Input id="role-name" value={name} onChange={(e) => setName(e.target.value)} maxLength={120} required />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="role-description">Description</Label>
            <Input id="role-description" value={description} onChange={(e) => setDescription(e.target.value)} />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="role-harness">Harness</Label>
            <Select value={harness ?? DEFAULT_OPTION} onValueChange={(v) => setHarness(v === DEFAULT_OPTION ? null : v)}>
              <SelectTrigger id="role-harness" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={DEFAULT_OPTION}>Default</SelectItem>
                {ROLE_HARNESSES.map((option) => (
                  <SelectItem key={option.value} value={option.value}>
                    {option.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-xs text-muted-foreground">Applies to new threads.</p>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="role-reasoning">Reasoning effort</Label>
            <Select
              value={reasoning ?? DEFAULT_OPTION}
              onValueChange={(v) => setReasoning(v === DEFAULT_OPTION ? null : v)}
            >
              <SelectTrigger id="role-reasoning" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={DEFAULT_OPTION}>Default</SelectItem>
                {ROLE_REASONING_LEVELS.map((level) => (
                  <SelectItem key={level} value={level}>
                    {level}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="role-model">Model</Label>
            <Input
              id="role-model"
              value={model}
              onChange={(e) => setModel(e.target.value)}
              placeholder="Default"
              className="font-mono"
            />
            <p className="text-xs text-muted-foreground">Replaces the model a message asks for.</p>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="role-repos">Repositories</Label>
            <Textarea
              id="role-repos"
              value={repos}
              onChange={(e) => setRepos(e.target.value)}
              placeholder="owner/name, one per line"
              rows={3}
              className="font-mono"
            />
          </div>
        </div>
        <Button type="submit" disabled={saving}>
          Save settings
        </Button>
      </form>
    </Card>
  );
}

function SkillsSection({ role, run }: { role: RoleProfile; run: Run }) {
  const qc = useQueryClient();
  const [query, setQuery] = useState("");
  const candidates = useSkillList({ tab: "directory", q: query });
  const linked = new Set(role.skills.map((skill) => skill.id));

  function save(skills: { id: string; always_apply: boolean }[]) {
    return run(() => updateRoleProfile(qc, role.id, { skills }));
  }
  const current = role.skills.map((skill) => ({ id: skill.id, always_apply: skill.always_apply }));

  return (
    <Card className="space-y-4 p-6">
      <div>
        <h2 className="text-base font-semibold">Skills</h2>
        <p className="text-sm text-muted-foreground">
          An always-applied skill is given to the agent in full when a thread starts. The others are named so the
          agent can read one when a task calls for it.
        </p>
      </div>
      {role.skills.length === 0 ? (
        <p className="text-sm text-muted-foreground">No skills linked.</p>
      ) : (
        <ul className="divide-y rounded-md border">
          {role.skills.map((skill) => (
            <li key={skill.id} className="flex items-center gap-3 px-3 py-2">
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2 text-sm font-medium">
                  {skill.name}
                  {skill.visibility === "private" && <Badge variant="outline">Private</Badge>}
                  {skill.archived && <Badge variant="secondary">Archived</Badge>}
                </div>
                <div className="truncate text-xs text-muted-foreground">{skill.description}</div>
              </div>
              <label className="flex items-center gap-2 text-xs whitespace-nowrap">
                <Checkbox
                  checked={skill.always_apply}
                  onCheckedChange={(checked) =>
                    save(
                      current.map((item) =>
                        item.id === skill.id ? { ...item, always_apply: checked === true } : item,
                      ),
                    )
                  }
                />
                Always apply
              </label>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={() => save(current.filter((item) => item.id !== skill.id))}
              >
                Remove
              </Button>
            </li>
          ))}
        </ul>
      )}
      <div className="space-y-2">
        <Input
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Search skills to add"
          aria-label="Search skills to add"
          className="max-w-sm"
        />
        <ul className="max-h-56 divide-y overflow-y-auto rounded-md border">
          {(candidates.data ?? [])
            .filter((skill) => !linked.has(skill.id))
            .map((skill) => (
              <li key={skill.id} className="flex items-center gap-3 px-3 py-2">
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 text-sm">
                    {skill.name}
                    {skill.visibility === "private" && <Badge variant="outline">Private</Badge>}
                  </div>
                  <div className="truncate text-xs text-muted-foreground">{skill.description}</div>
                </div>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    // A private skill can't be read on demand by the agent, so it starts always applied.
                    save([...current, { id: skill.id, always_apply: skill.visibility === "private" }])
                  }
                >
                  Add
                </Button>
              </li>
            ))}
        </ul>
      </div>
    </Card>
  );
}

function memberLabel(member: RoleMember): string {
  if (member.user_email) return member.user_email;
  if (member.slack_channel_id) return `Slack channel ${member.slack_channel_id}`;
  return member.name || member.foreign_id || member.principal_id;
}

function MembersSection({ role, run }: { role: RoleProfile; run: Run }) {
  const qc = useQueryClient();
  const [email, setEmail] = useState("");
  const [channel, setChannel] = useState("");

  return (
    <Card className="space-y-4 p-6">
      <div>
        <h2 className="text-base font-semibold">Members</h2>
        <p className="text-sm text-muted-foreground">
          People added here can use and edit the role. A Slack channel added here makes the agent use the role in
          that channel; it gives nobody edit rights.
        </p>
      </div>
      <ul className="divide-y rounded-md border">
        {role.members.map((member) => (
          <li key={member.principal_id} className="flex items-center gap-3 px-3 py-2 text-sm">
            <span className="min-w-0 flex-1 truncate">{memberLabel(member)}</span>
            <Badge variant="outline" className="font-mono text-[11px]">
              {member.kind}
            </Badge>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              onClick={() => run(() => removeRoleMember(qc, role.id, member.principal_id))}
            >
              Remove
            </Button>
          </li>
        ))}
        {role.members.length === 0 && <li className="px-3 py-2 text-sm text-muted-foreground">No members.</li>}
      </ul>
      <div className="grid gap-3 sm:grid-cols-2">
        <form
          className="flex items-center gap-2"
          onSubmit={async (event) => {
            event.preventDefault();
            if (await run(() => addRoleMember(qc, role.id, { email: email.trim() }))) setEmail("");
          }}
        >
          <Input
            type="email"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            placeholder="teammate@example.com"
            aria-label="Person's email"
          />
          <Button type="submit" variant="outline" disabled={!email.trim()}>
            Add person
          </Button>
        </form>
        <form
          className="flex items-center gap-2"
          onSubmit={async (event) => {
            event.preventDefault();
            if (await run(() => addRoleMember(qc, role.id, { slack_channel_id: channel.trim() }))) setChannel("");
          }}
        >
          <Input
            value={channel}
            onChange={(e) => setChannel(e.target.value)}
            placeholder="Slack channel ID (C…)"
            aria-label="Slack channel ID"
            className="font-mono"
          />
          <Button type="submit" variant="outline" disabled={!channel.trim()}>
            Add channel
          </Button>
        </form>
      </div>
    </Card>
  );
}

function SecretsSection({ role, run }: { role: RoleProfile; run: Run }) {
  const qc = useQueryClient();
  const me = useSession();
  const grants = useRoleGrants(role.id);
  const attachable = useAttachableSecrets();
  const granted = new Set((grants.data ?? []).map((grant) => grant.grantable?.id));
  const options = (attachable.data ?? []).filter((secret) => !granted.has(secret.id));
  const [selected, setSelected] = useState("");

  return (
    <Card className="space-y-4 p-6">
      <div>
        <h2 className="text-base font-semibold">Secrets</h2>
        <p className="text-sm text-muted-foreground">
          Every member, and everyone in a member channel, can use a secret attached here through the agent.
          {!me.acting_admin && " You can attach secrets you created."}
        </p>
      </div>
      <ul className="divide-y rounded-md border">
        {(grants.data ?? []).map((grant) => (
          <li key={grant.id} className="flex items-center gap-3 px-3 py-2 text-sm">
            <span className="min-w-0 flex-1 truncate">
              {grant.grantable?.name || grant.grantable?.foreign_id || grant.grantable?.id || grant.id}
            </span>
            {grant.grantable && <Badge variant="outline">{grant.grantable.kind_label}</Badge>}
            <Button type="button" variant="ghost" size="sm" onClick={() => run(() => removeRoleGrant(qc, role.id, grant.id))}>
              Remove
            </Button>
          </li>
        ))}
        {(grants.data ?? []).length === 0 && (
          <li className="px-3 py-2 text-sm text-muted-foreground">No secrets attached.</li>
        )}
      </ul>
      <form
        className="flex max-w-md items-center gap-2"
        onSubmit={async (event) => {
          event.preventDefault();
          if (await run(() => addRoleGrant(qc, role.id, selected))) setSelected("");
        }}
      >
        <Select value={selected} onValueChange={setSelected} disabled={options.length === 0}>
          <SelectTrigger className="w-full" aria-label="Secret to attach">
            <SelectValue placeholder={options.length === 0 ? "No secrets of yours to attach" : "Choose a secret"} />
          </SelectTrigger>
          <SelectContent>
            {options.map((secret) => (
              <SelectItem key={secret.id} value={secret.id}>
                {secret.name || secret.id}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button type="submit" variant="outline" disabled={!selected}>
          Attach
        </Button>
      </form>
    </Card>
  );
}

const ACTION_LABELS: Record<string, string> = {
  created: "Created the role",
  updated: "Changed",
  member_added: "Added member",
  member_removed: "Removed member",
  grant_added: "Attached secret",
  grant_removed: "Removed secret",
};

function revisionSummary(entry: RoleRevision): string {
  const label = ACTION_LABELS[entry.action] ?? entry.action;
  const detail = entry.detail;
  if (entry.action === "updated" && Array.isArray(detail.changed)) {
    return `${label} ${detail.changed.join(", ").replace(/_/g, " ")}`;
  }
  const named = (detail.secret ?? detail) as { name?: string | null; foreign_id?: string | null };
  const subject = named.name || named.foreign_id;
  return subject ? `${label} ${subject}` : label;
}

function HistorySection({ id }: { id: string }) {
  const history = useRoleHistory(id);
  return (
    <Card className="space-y-4 p-6">
      <h2 className="text-base font-semibold">History</h2>
      {history.isError && <ErrorAlert>{errorMessage(history.error)}</ErrorAlert>}
      <ul className="divide-y rounded-md border">
        {(history.data ?? []).map((entry) => (
          <li key={entry.id} className="flex items-center gap-3 px-3 py-2 text-sm">
            <span className="min-w-0 flex-1 truncate">{revisionSummary(entry)}</span>
            <span className="text-xs text-muted-foreground">{entry.actor_email ?? "system"}</span>
            <LocalTime value={entry.created_at} className="text-xs text-muted-foreground" />
          </li>
        ))}
      </ul>
    </Card>
  );
}
