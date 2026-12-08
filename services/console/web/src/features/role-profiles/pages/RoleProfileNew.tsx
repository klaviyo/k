import { useEffect } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { useQueryClient } from "@tanstack/react-query";
import { FormProvider, useForm } from "react-hook-form";
import { Link, useNavigate, useSearchParams } from "react-router";
import { toast } from "sonner";
import { z } from "zod";

import { ErrorAlert } from "@/components/alerts";
import { BackLink } from "@/components/back-link";
import { FormSection, SelectField, TextareaField, TextField } from "@/components/form/fields";
import { applyApiErrors, FormErrorSummary } from "@/components/form/form-errors";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";
import { Button } from "@/components/ui/button";
import { useTeams } from "@/features/teams/api";
import { errorMessage } from "@/lib/api";
import { useSubmit } from "@/lib/use-submit";

import { createRoleProfile, type RoleProfileInput } from "../api";

const schema = z.object({
  name: z.string().trim().min(1, "can't be blank").max(120, "is too long (maximum is 120 characters)"),
  description: z.string().trim(),
  team_id: z.string(),
});

type Values = z.infer<typeof schema>;
const FIELDS = ["name", "description", "team_id"] as const;

export default function RoleProfileNewPage() {
  return (
    <RequireAccess allowed={(me) => me.acting_admin}>
      <RoleProfileNew />
    </RequireAccess>
  );
}

function RoleProfileNew() {
  const navigate = useNavigate();
  const [params] = useSearchParams();
  const teams = useTeams();
  const queryClient = useQueryClient();
  const create = useSubmit((data: RoleProfileInput) => createRoleProfile(queryClient, data));
  const requestedTeam = params.get("team");
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { name: "", description: "", team_id: requestedTeam || "none" },
  });

  useEffect(() => {
    if (!requestedTeam) return;
    if (teams.isError) {
      form.setValue("team_id", "none");
    } else if (teams.data && !teams.data.some((team) => team.id === requestedTeam)) {
      form.setValue("team_id", "none");
    }
  }, [form, requestedTeam, teams.data, teams.isError]);

  const submit = form.handleSubmit(async (values) => {
    try {
      const role = await create.run({
        name: values.name,
        description: values.description || null,
        team_id: values.team_id === "none" ? null : values.team_id,
      });
      toast.success("Role created.");
      navigate(`/console/my-roles/${role.id}`);
    } catch (submitError) {
      applyApiErrors(form.setError, submitError, FIELDS);
    }
  });

  return (
    <>
      <div className="mb-2">
        <BackLink to="/console/my-roles">back to roles</BackLink>
      </div>
      <PageHeader title="New Role" />
      {teams.isError && <ErrorAlert>{errorMessage(teams.error)}</ErrorAlert>}
      <FormErrorSummary error={create.error} subject="Role" />
      <FormProvider {...form}>
        <form onSubmit={submit} className="max-w-2xl space-y-6" noValidate>
          <FormSection title="Identity">
            <div className="space-y-5">
              <TextField control={form.control} name="name" label="Name" placeholder="Checkout team" />
              <SelectField
                control={form.control}
                name="team_id"
                label="Team"
                disabled={teams.isPending || teams.isError}
                options={[
                  { value: "none", label: "None (Admin-only)" },
                  ...(teams.data ?? []).map((team) => ({ value: team.id, label: team.name })),
                ]}
              />
              <TextareaField
                control={form.control}
                name="description"
                label="Description"
                hint="Optional. What the role is for and who should use it."
              />
            </div>
          </FormSection>
          <div className="flex items-center gap-3">
            <Button type="submit" disabled={form.formState.isSubmitting || (Boolean(requestedTeam) && teams.isPending)}>
              Create role
            </Button>
            <Button asChild variant="secondary">
              <Link to="/console/my-roles">Cancel</Link>
            </Button>
          </div>
        </form>
      </FormProvider>
    </>
  );
}
