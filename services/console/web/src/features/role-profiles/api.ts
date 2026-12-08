import { useQuery, useSuspenseQuery, type QueryClient } from "@tanstack/react-query";

import type { SlackChannelLoader, SlackChannelOption } from "@/components/slack-channel-picker";
import { api, type DataEnvelope } from "@/lib/api";
import { createQueryKeys } from "@/lib/query-keys";

export const roleProfileKeys = createQueryKeys("role-profiles");

export const ROLE_HARNESSES = [
  { value: "codex", label: "Codex" },
  { value: "claudecode", label: "Claude Code" },
  { value: "nanocode", label: "Nanocode" },
  { value: "amp", label: "Amp" },
  { value: "hermes", label: "Hermes" },
  { value: "pi", label: "Pi" },
  { value: "omp", label: "Omp" },
] as const;

export const ROLE_REASONING_LEVELS = [
  "none",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
  "ultra",
] as const;

export interface RoleSkill {
  id: string;
  name: string;
  description: string;
  visibility: "private" | "shared";
  always_apply: boolean;
  archived: boolean;
  /** The skill belongs to this role, rather than being a catalog skill it links to. */
  owned: boolean;
}

/** A skill a role owns, in full. */
export interface RoleOwnedSkill {
  id: string;
  name: string;
  description: string;
  instructions: string;
  lock_version: number;
  updated_at: string;
}

export interface RoleSkillInput {
  name: string;
  description: string;
  instructions: string;
  lock_version?: number;
}

export interface RoleMember {
  principal_id: string;
  foreign_id: string | null;
  name: string | null;
  kind: string;
  slack_channel_id: string | null;
  slack_channel_name: string | null;
  user_email: string | null;
}

export interface RoleProfile {
  id: string;
  foreign_id: string | null;
  name: string | null;
  assign_by_default: boolean;
  /** Whether the role's members may edit it (otherwise only admins). */
  member_managed: boolean;
  description: string | null;
  harness: string | null;
  model: string | null;
  reasoning_effort: string | null;
  repos: string[];
  skills: RoleSkill[];
  members: RoleMember[];
  created_by_email: string | null;
  created_at: string;
  updated_at: string;
}

export interface RoleProfileInput {
  name?: string;
  description?: string | null;
  harness?: string | null;
  model?: string | null;
  reasoning_effort?: string | null;
  repos?: string[];
  skills?: { id: string; always_apply: boolean }[];
}

export interface RoleMemberInput {
  email?: string;
  slack_channel_id?: string;
  principal_id?: string;
}

export interface RoleGrant {
  id: string;
  grantable?: { kind: string; kind_label: string; id: string; foreign_id: string | null; name: string | null };
}

export interface AttachableSecret {
  id: string;
  name: string | null;
  description: string | null;
  kind: string;
}

export interface RoleRevision {
  id: number;
  action: string;
  detail: Record<string, unknown>;
  actor_email: string | null;
  created_at: string;
}

const base = "/api/v1/console/role_profiles";

export function useRoleProfileList() {
  return useQuery({
    queryKey: roleProfileKeys.list(),
    queryFn: ({ signal }) => api.get<DataEnvelope<RoleProfile[]>>(base, undefined, signal),
    select: (body) => body.data,
  });
}

export function useRoleProfile(id: string) {
  return useSuspenseQuery({
    queryKey: roleProfileKeys.detail(id),
    queryFn: ({ signal }) => api.get<DataEnvelope<RoleProfile>>(`${base}/${id}`, undefined, signal),
    select: (body) => body.data,
  });
}

export function useRoleSkill(roleId: string, skillId: string) {
  return useSuspenseQuery({
    queryKey: [...roleProfileKeys.detail(roleId), "skills", skillId],
    queryFn: ({ signal }) =>
      api.get<DataEnvelope<RoleOwnedSkill>>(`${base}/${roleId}/skills/${skillId}`, undefined, signal),
    select: (body) => body.data,
    // The edit form starts from what is stored now, not from a cached copy.
    staleTime: 0,
    gcTime: 0,
  });
}

export function useRoleGrants(id: string) {
  return useQuery({
    queryKey: [...roleProfileKeys.detail(id), "grants"],
    queryFn: ({ signal }) => api.get<DataEnvelope<RoleGrant[]>>(`${base}/${id}/grants`, undefined, signal),
    select: (body) => body.data,
  });
}

export function useAttachableSecrets() {
  return useQuery({
    queryKey: [...roleProfileKeys.all, "attachable_secrets"],
    queryFn: ({ signal }) =>
      api.get<DataEnvelope<AttachableSecret[]>>(`${base}/attachable_secrets`, undefined, signal),
    select: (body) => body.data,
  });
}

export function useRoleHistory(id: string) {
  return useQuery({
    queryKey: [...roleProfileKeys.detail(id), "history"],
    queryFn: ({ signal }) => api.get<DataEnvelope<RoleRevision[]>>(`${base}/${id}/history`, undefined, signal),
    select: (body) => body.data,
  });
}

/** Everything shown for one role changes together; refetch it all after a write. */
function refresh(qc: QueryClient, id: string) {
  return Promise.all([
    qc.invalidateQueries({ queryKey: roleProfileKeys.detail(id) }),
    qc.invalidateQueries({ queryKey: roleProfileKeys.lists() }),
  ]);
}

export async function createRoleProfile(qc: QueryClient, data: RoleProfileInput): Promise<RoleProfile> {
  const body = await api.post<DataEnvelope<RoleProfile>>(base, { data });
  await qc.invalidateQueries({ queryKey: roleProfileKeys.lists() });
  return body.data;
}

export async function updateRoleProfile(qc: QueryClient, id: string, data: RoleProfileInput) {
  await api.patch<DataEnvelope<RoleProfile>>(`${base}/${id}`, { data });
  await refresh(qc, id);
}

export async function createRoleSkill(qc: QueryClient, roleId: string, data: RoleSkillInput) {
  await api.post<DataEnvelope<RoleOwnedSkill>>(`${base}/${roleId}/skills`, { data });
  await refresh(qc, roleId);
}

export async function updateRoleSkill(qc: QueryClient, roleId: string, skillId: string, data: RoleSkillInput) {
  await api.patch<DataEnvelope<RoleOwnedSkill>>(`${base}/${roleId}/skills/${skillId}`, { data });
  await refresh(qc, roleId);
}

export async function addRoleMember(qc: QueryClient, id: string, data: RoleMemberInput) {
  await api.post<DataEnvelope<RoleProfile>>(`${base}/${id}/members`, { data });
  await refresh(qc, id);
}

export async function removeRoleMember(qc: QueryClient, id: string, principalId: string) {
  await api.delete(`${base}/${id}/members/${principalId}`);
  await refresh(qc, id);
}

export async function addRoleGrant(qc: QueryClient, id: string, staticSecretId: string) {
  await api.post<DataEnvelope<RoleGrant>>(`${base}/${id}/grants`, { data: { static_secret_id: staticSecretId } });
  await refresh(qc, id);
}

export async function removeRoleGrant(qc: QueryClient, id: string, grantId: string) {
  await api.delete(`${base}/${id}/grants/${grantId}`);
  await refresh(qc, id);
}

interface ChannelOptionsResponse {
  data: SlackChannelOption[];
  meta: { catalog_error: string | null };
}

/**
 * Channel search for the member picker: public channels plus private channels
 * the caller's linked Slack account shares with the bot.
 */
export const roleChannelLoader: SlackChannelLoader = async (query, signal) => {
  const body = await api.get<ChannelOptionsResponse>(`${base}/slack_channel_options`, { q: query }, signal);
  return { options: body.data, error: body.meta.catalog_error };
};
