import { Suspense } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams } from "react-router";
import { toast } from "sonner";

import { BackLink } from "@/components/back-link";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";

import { updateRoleSkill, useRoleProfile, useRoleSkill } from "../api";
import { RoleSkillForm } from "../sections/RoleSkillForm";

export default function RoleSkillEditPage() {
  const { id = "", skillId = "" } = useParams();
  return (
    <RequireAccess allowed={(me) => me.user.status === "active"}>
      <Suspense fallback={null}>
        <RoleSkillEdit id={id} skillId={skillId} />
      </Suspense>
    </RequireAccess>
  );
}

function RoleSkillEdit({ id, skillId }: { id: string; skillId: string }) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { data: role } = useRoleProfile(id);
  const { data: skill } = useRoleSkill(id, skillId);
  const roleName = role.name || role.foreign_id || role.id;
  const rolePath = `/console/my-roles/${role.id}`;

  return (
    <>
      <div className="mb-2">
        <BackLink to={rolePath}>{`back to ${roleName}`}</BackLink>
      </div>
      <PageHeader title="Edit Skill" documentTitle={`Edit ${skill.name}`} subtitle={`This skill belongs to ${roleName}.`} />
      <RoleSkillForm
        key={skill.lock_version}
        skill={skill}
        cancelTo={rolePath}
        onSubmit={async (input) => {
          await updateRoleSkill(queryClient, role.id, skill.id, input);
          toast.success("Skill saved.");
          navigate(rolePath);
        }}
      />
    </>
  );
}
