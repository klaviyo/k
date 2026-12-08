import { Suspense, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "react-router";
import { toast } from "sonner";

import { ErrorAlert } from "@/components/alerts";
import { BackLink } from "@/components/back-link";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { LocalTime } from "@/components/local-time";
import { PageHeader } from "@/components/page-header";
import { SlackChannelPicker } from "@/components/slack-channel-picker";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useSession } from "@/app/session";
import { useSkillList, type SkillSummary } from "@/features/skills/api";
import { useTeams } from "@/features/teams/api";
import { TeamBadge } from "@/features/teams/sections/TeamBadge";
import { errorMessage } from "@/lib/api";

import {
  ROLE_HARNESSES,
  ROLE_REASONING_LEVELS,
  addRoleGrant,
  addRoleBinding,
  deleteRoleProfile,
  removeRoleGrant,
  removeRoleBinding,
  roleChannelLoader,
  updateRoleProfile,
  useAttachableSecrets,
  useRoleGrants,
  useRoleHistory,
  useRoleProfile,
  type RoleBinding,
  type RoleProfile,
  type RoleRevision,
} from "../api";

const DEFAULT_OPTION = "__default__";

export default function RoleProfileDetailPage() {
  const { id = "" } = useParams();
  return (
    <Suspense fallback={<div className="text-sm text-muted-foreground">Loading role...</div>}>
      <RoleProfileDetail key={id} id={id} />
    </Suspense>
  );
}

function RoleProfileDetail({ id }: { id: string }) {
  const { data: role } = useRoleProfile(id);
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { acting_admin: admin } = useSession();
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
      toast.error(errorMessage(err));
      return false;
    }
  }

  return (
    <div className="space-y-6">
      <BackLink to="/console/my-roles">Roles</BackLink>
      <PageHeader
        title={role.name || role.foreign_id || role.id}
        subtitle={role.team ? <TeamBadge team={role.team} /> : role.assign_by_default ? "Default role" : undefined}
        actions={admin && (
          <ConfirmDialog
            trigger={<Button variant="destructive">Delete role</Button>}
            title={`Delete ${role.name || role.foreign_id || role.id}?`}
            description="This removes the role's bindings and grants. Skills owned by the role return to their authors."
            confirmLabel="Delete role"
            onConfirm={async () => {
              if (await run(() => deleteRoleProfile(qc, id), "Role deleted.")) navigate("/console/my-roles");
            }}
          />
        )}
      />
      {error && <ErrorAlert>{error}</ErrorAlert>}
      {admin ? (
        <SettingsSection
          key={JSON.stringify([
            role.id,
            role.name,
            role.team?.id ?? null,
            role.description,
            role.harness,
            role.model,
            role.reasoning_effort,
            role.repos,
          ])}
          role={role}
          run={run}
        />
      ) : (
        <ReadOnlySettings role={role} />
      )}
      <SkillsSection role={role} run={run} admin={admin} />
      <BindingsSection role={role} run={run} admin={admin} />
      <SecretsSection role={role} run={run} admin={admin} />
      <HistorySection id={role.id} />
    </div>
  );
}

type Run = (action: () => Promise<unknown>, done?: string) => Promise<boolean>;

function ReadOnlySettings({ role }: { role: RoleProfile }) {
  const settings = [
    ["Description", role.description || "—"],
    ["Harness", role.harness || "Default"],
    ["Model", role.model || "Default"],
    ["Reasoning effort", role.reasoning_effort || "Default"],
    ["Repositories", role.repos.join("\n") || "—"],
  ];
  return (
    <Card className="space-y-4 p-6">
      <h2 className="text-base font-semibold">Settings</h2>
      <dl className="grid gap-4 sm:grid-cols-2">
        {settings.map(([label, value]) => (
          <div key={label} className="space-y-1">
            <dt className="text-sm font-medium">{label}</dt>
            <dd className="break-words whitespace-pre-wrap text-sm text-muted-foreground">{value}</dd>
          </div>
        ))}
      </dl>
    </Card>
  );
}

function SettingsSection({ role, run }: { role: RoleProfile; run: Run }) {
  const qc = useQueryClient();
  const teams = useTeams();
  const [team, setTeam] = useState(role.team?.id ?? DEFAULT_OPTION);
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
    const initialTeam = role.team?.id ?? DEFAULT_OPTION;
    const teamChanged = team !== initialTeam;
    await run(
      () =>
        updateRoleProfile(qc, role.id, {
          name,
          ...(teamChanged ? { team_id: team === DEFAULT_OPTION ? null : team } : {}),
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
        {teams.isError && <ErrorAlert>{errorMessage(teams.error)}</ErrorAlert>}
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
            <Label htmlFor="role-team">Team</Label>
            <Select value={team} onValueChange={setTeam} disabled={role.assign_by_default || teams.isPending || teams.isError}>
              <SelectTrigger id="role-team" className="w-full"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value={DEFAULT_OPTION}>None (Admin-only)</SelectItem>
                {(teams.data ?? []).map((option) => (
                  <SelectItem key={option.id} value={option.id}>{option.name}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            {role.assign_by_default && <p className="text-xs text-muted-foreground">Default roles cannot belong to a team.</p>}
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

const ALWAYS_APPLY_HINT =
  "Always apply: the agent gets the skill's full text at the start of every thread. Otherwise it sees only the name and description, and opens the skill when a task calls for it.";

function SkillsSection({ role, run, admin }: { role: RoleProfile; run: Run; admin: boolean }) {
  const qc = useQueryClient();
  const session = useSession();
  const [importing, setImporting] = useState(false);
  const skillPath = (skill: RoleProfile["skills"][number]) =>
    skill.owned ? `/console/my-roles/${role.id}/skills/${skill.id}` : `/console/skills/${skill.id}`;

  function save(skills: { id: string; always_apply: boolean }[]) {
    return run(() => updateRoleProfile(qc, role.id, { skills }));
  }
  const current = role.skills.map((skill) => ({ id: skill.id, always_apply: skill.always_apply }));

  return (
    <Card className="space-y-4 p-6">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div>
          <h2 className="text-base font-semibold">Skills</h2>
          <p className="text-sm text-muted-foreground">
            Skills available to the agent when it uses this role.
          </p>
        </div>
        {admin && (
          <div className="flex shrink-0 items-center gap-2">
            <Button type="button" variant="outline" onClick={() => setImporting(true)}>
              Import skill
            </Button>
            <Button asChild>
              <Link to={`/console/my-roles/${role.id}/skills/new`}>New skill</Link>
            </Button>
          </div>
        )}
      </div>
      {admin && <p className="text-xs text-muted-foreground">{ALWAYS_APPLY_HINT}</p>}
      {role.skills.length === 0 ? (
        <p className="text-sm text-muted-foreground">No skills yet.</p>
      ) : (
        <ul className="divide-y rounded-md border">
          {role.skills.map((skill) => (
            <li key={skill.id} className="flex flex-wrap items-center gap-3 px-3 py-2">
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2 text-sm font-medium">
                  {skill.owned || (session.nav.skills && (admin || skill.visibility === "shared")) ? (
                    <Link to={skillPath(skill)} className="text-primary hover:underline">
                      {skill.name}
                    </Link>
                  ) : (
                    skill.name
                  )}
                  {!skill.owned && <Badge variant="outline">Imported</Badge>}
                  {!skill.owned && skill.visibility === "private" && <Badge variant="outline">Private</Badge>}
                  {skill.archived && <Badge variant="secondary">Archived</Badge>}
                </div>
                <div className="truncate text-xs text-muted-foreground">{skill.description}</div>
              </div>
              {admin ? (
                <label className="flex items-center gap-2 text-xs whitespace-nowrap" title={ALWAYS_APPLY_HINT}>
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
              ) : skill.always_apply && <Badge variant="outline">Always apply</Badge>}
              {admin && (skill.owned ? (
                <>
                  <Button asChild variant="ghost" size="sm">
                    <Link to={`${skillPath(skill)}/edit`}>Edit</Link>
                  </Button>
                  <ConfirmDialog
                    trigger={
                      <Button type="button" variant="ghost" size="sm">
                        Delete
                      </Button>
                    }
                    title={`Delete ${skill.name}?`}
                    description="This archives the skill and removes it from the role."
                    confirmLabel="Delete skill"
                    onConfirm={async () => {
                      await save(current.filter((item) => item.id !== skill.id));
                    }}
                  />
                </>
              ) : (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => save(current.filter((item) => item.id !== skill.id))}
                >
                  Remove
                </Button>
              ))}
            </li>
          ))}
        </ul>
      )}
      {admin && (
        <ImportSkillSheet
          open={importing}
          onOpenChange={setImporting}
          linked={role.skills.map((skill) => skill.id)}
          onImport={(skill) => save([...current, { id: skill.id, always_apply: false }])}
        />
      )}
    </Card>
  );
}

/** Search the skills the caller can read and link one to the role. */
function ImportSkillSheet({
  open,
  onOpenChange,
  linked,
  onImport,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  linked: string[];
  onImport: (skill: SkillSummary) => Promise<boolean>;
}) {
  const [query, setQuery] = useState("");
  const shared = useSkillList({ tab: "directory", q: query });
  const mine = useSkillList({ tab: "mine", q: query });
  const candidates = {
    isLoading: shared.isLoading || mine.isLoading,
    isError: shared.isError || mine.isError,
    error: shared.error ?? mine.error,
  };
  // The caller's own skills first, private ones included; then everything shared.
  const seen = new Set(linked);
  const results: SkillSummary[] = [];
  for (const skill of [...(mine.data ?? []), ...(shared.data ?? [])]) {
    if (seen.has(skill.id)) continue;
    seen.add(skill.id);
    results.push(skill);
  }

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="flex w-full flex-col gap-0 sm:max-w-md">
        <SheetHeader>
          <SheetTitle>Import skill</SheetTitle>
          <SheetDescription>
            Link an existing shared or private skill to this role. Agents running on this role's bound surfaces can
            read it.
          </SheetDescription>
        </SheetHeader>
        <div className="flex min-h-0 flex-1 flex-col gap-3 px-4 pb-4">
          <Input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="Search skills"
            aria-label="Search skills"
            autoFocus
          />
          {candidates.isError && <ErrorAlert>{errorMessage(candidates.error)}</ErrorAlert>}
          {!candidates.isError && (
            <ul className="min-h-0 flex-1 divide-y overflow-y-auto rounded-md border">
              {results.map((skill) => (
                <li key={skill.id} className="flex items-center gap-3 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2 text-sm">
                      {skill.name}
                      {skill.visibility === "private" && <Badge variant="outline">Private</Badge>}
                    </div>
                    <div className="truncate text-xs text-muted-foreground">{skill.description}</div>
                  </div>
                  <Button type="button" variant="outline" size="sm" onClick={() => onImport(skill)}>
                    Import
                  </Button>
                </li>
              ))}
              {!candidates.isLoading && results.length === 0 && (
                <li className="px-3 py-2 text-sm text-muted-foreground">
                  {query.trim() ? "No matching skills." : "No more skills to import."}
                </li>
              )}
            </ul>
          )}
        </div>
      </SheetContent>
    </Sheet>
  );
}

/** Channels only: a role is bound to a channel, never to a DM or a person's Slack id. */
const SLACK_CHANNEL_PATTERN = /^[CG][A-Z0-9]{8,}$/;

/** Principal kinds that are places the agent works, not people. */
const BINDING_KINDS: Record<string, string> = {
  slack_channel: "Slack channel",
  discord_channel: "Discord channel",
  teams_conversation: "Teams conversation",
  linear_issue: "Linear issue",
};

function bindingLabel(binding: RoleBinding): string {
  if (binding.slack_channel_id) {
    return binding.slack_channel_name
      ? `#${binding.slack_channel_name} (${binding.slack_channel_id})`
      : binding.slack_channel_id;
  }
  return binding.name || binding.foreign_id || binding.principal_id;
}

function BindingsSection({ role, run, admin }: { role: RoleProfile; run: Run; admin: boolean }) {
  const qc = useQueryClient();
  const [channel, setChannel] = useState("");
  const [channelPickerKey, setChannelPickerKey] = useState(0);

  return (
    <Card className="space-y-4 p-6">
      <div>
        <h2 className="text-base font-semibold">Bindings</h2>
        <p className="text-sm text-muted-foreground">
          Places where the agent uses this role.
        </p>
      </div>
      {role.bindings.length === 0 ? (
        <p className="text-sm text-muted-foreground">No bindings.</p>
      ) : (
        <ul className="divide-y rounded-md border">
          {role.bindings.map((binding) => (
            <li key={binding.principal_id} className="flex flex-wrap items-center gap-3 px-3 py-2 text-sm">
              <span className="min-w-0 flex-1 break-words">{bindingLabel(binding)}</span>
              <Badge variant="outline">{BINDING_KINDS[binding.kind] ?? binding.kind}</Badge>
              {admin && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => run(() => removeRoleBinding(qc, role.id, binding.principal_id))}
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
          className="flex max-w-md items-start gap-2"
          onSubmit={async (event) => {
            event.preventDefault();
            if (await run(() => addRoleBinding(qc, role.id, { slack_channel_id: channel.trim() }))) {
              setChannel("");
              setChannelPickerKey((key) => key + 1);
            }
          }}
        >
          <div className="min-w-0 flex-1">
            <SlackChannelPicker
              key={channelPickerKey}
              loadOptions={roleChannelLoader}
              value=""
              onChange={setChannel}
              pattern={SLACK_CHANNEL_PATTERN}
              placeholder="Search Slack channels or enter an ID"
              aria-label="Slack channel"
            />
          </div>
          <Button type="submit" variant="outline" disabled={!channel.trim()}>
            Bind channel
          </Button>
        </form>
      )}
    </Card>
  );
}

function SecretsSection({ role, run, admin }: { role: RoleProfile; run: Run; admin: boolean }) {
  const qc = useQueryClient();
  const grants = useRoleGrants(role.id);
  const attachable = useAttachableSecrets(admin);
  const granted = new Set((grants.data ?? []).map((grant) => grant.grantable?.id));
  const options = (attachable.data ?? []).filter((secret) => !granted.has(secret.id));
  const [selected, setSelected] = useState("");

  return (
    <Card className="space-y-4 p-6">
      <h2 className="text-base font-semibold">Secrets</h2>
      {grants.isError ? (
        <ErrorAlert>{errorMessage(grants.error)}</ErrorAlert>
      ) : grants.isPending ? (
        <p className="text-sm text-muted-foreground">Loading secrets...</p>
      ) : (
        <ul className="divide-y rounded-md border">
          {(grants.data ?? []).map((grant) => (
            <li key={grant.id} className="flex items-center gap-3 px-3 py-2 text-sm">
              <span className="min-w-0 flex-1 truncate">
                {grant.grantable?.name || grant.grantable?.foreign_id || grant.grantable?.id || grant.id}
              </span>
              {grant.grantable && <Badge variant="outline">{grant.grantable.kind_label}</Badge>}
              {admin && <Button type="button" variant="ghost" size="sm" onClick={() => run(() => removeRoleGrant(qc, role.id, grant.id))}>
                Remove
              </Button>}
            </li>
          ))}
          {(grants.data ?? []).length === 0 && (
            <li className="px-3 py-2 text-sm text-muted-foreground">No secrets attached.</li>
          )}
        </ul>
      )}
      {admin && attachable.isError && <ErrorAlert>{errorMessage(attachable.error)}</ErrorAlert>}
      {admin && attachable.isSuccess && (
        <form
          className="flex max-w-md items-center gap-2"
          onSubmit={async (event) => {
            event.preventDefault();
            if (await run(() => addRoleGrant(qc, role.id, selected))) setSelected("");
          }}
        >
          <Select value={selected} onValueChange={setSelected} disabled={options.length === 0}>
            <SelectTrigger className="w-full" aria-label="Secret to attach">
              <SelectValue placeholder={options.length === 0 ? "No secrets to attach" : "Choose a secret"} />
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
      )}
    </Card>
  );
}

const ACTION_LABELS: Record<string, string> = {
  created: "Created the role",
  updated: "Changed",
  skill_created: "Created skill",
  skill_updated: "Edited skill",
  binding_added: "Added binding",
  binding_removed: "Removed binding",
  member_added: "Added member",
  member_removed: "Removed member",
  grant_added: "Attached secret",
  grant_removed: "Removed secret",
};

function revisionSummary(entry: RoleRevision): string {
  const detail = entry.detail;
  const binding = typeof detail.kind === "string" && detail.kind in BINDING_KINDS;
  const label =
    binding && entry.action === "member_added"
      ? "Added binding"
      : binding && entry.action === "member_removed"
        ? "Removed binding"
        : (ACTION_LABELS[entry.action] ?? entry.action);
  if (entry.action === "updated" && Array.isArray(detail.changed)) {
    return `${label} ${detail.changed.join(", ").replace(/_/g, " ")}`;
  }
  const named = (detail.secret ?? detail) as { name?: string | null; foreign_id?: string | null };
  const subject = named.name || named.foreign_id;
  return subject ? `${label} ${subject}` : label;
}

function HistorySection({ id }: { id: string }) {
  const history = useRoleHistory(id);
  const entries = history.data ?? [];
  return (
    <Card className="space-y-4 p-6">
      <h2 className="text-base font-semibold">History</h2>
      {history.isError && <ErrorAlert>{errorMessage(history.error)}</ErrorAlert>}
      {!history.isError && (
        history.isLoading ? (
          <p className="text-sm text-muted-foreground">Loading history...</p>
        ) : entries.length === 0 ? (
          <p className="text-sm text-muted-foreground">No history yet.</p>
        ) : (
          <ul className="divide-y rounded-md border">
            {entries.map((entry) => (
              <li key={entry.id} className="flex items-center gap-3 px-3 py-2 text-sm">
                <span className="min-w-0 flex-1 truncate">{revisionSummary(entry)}</span>
                <span className="text-xs text-muted-foreground">{entry.actor_email ?? "system"}</span>
                <LocalTime value={entry.created_at} className="text-xs text-muted-foreground" />
              </li>
            ))}
          </ul>
        )
      )}
    </Card>
  );
}
