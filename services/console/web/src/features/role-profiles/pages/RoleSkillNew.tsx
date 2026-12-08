import { Suspense } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams } from "react-router";
import { toast } from "sonner";

import { BackLink } from "@/components/back-link";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";

import { createRoleSkill, useRoleProfile } from "../api";
import { RoleSkillForm } from "../sections/RoleSkillForm";

export default function RoleSkillNewPage() {
  const { id = "" } = useParams();
  return (
    <RequireAccess allowed={(me) => me.user.status === "active"}>
      <Suspense fallback={null}>
        <RoleSkillNew id={id} />
      </Suspense>
    </RequireAccess>
  );
}

function RoleSkillNew({ id }: { id: string }) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { data: role } = useRoleProfile(id);
  const roleName = role.name || role.foreign_id || role.id;
  const rolePath = `/console/my-roles/${role.id}`;

  return (
    <>
      <div className="mb-2">
        <BackLink to={rolePath}>{`back to ${roleName}`}</BackLink>
      </div>
      <PageHeader
        title="New Skill"
        subtitle={`This skill belongs to ${roleName}. Only people on the role can see or edit it, and it is not listed with the shared skills.`}
      />
      <RoleSkillForm
        cancelTo={rolePath}
        onSubmit={async (input) => {
          await createRoleSkill(queryClient, role.id, input);
          toast.success("Skill created.");
          navigate(rolePath);
        }}
      />
    </>
  );
}
