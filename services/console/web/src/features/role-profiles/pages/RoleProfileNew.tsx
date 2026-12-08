import { zodResolver } from "@hookform/resolvers/zod";
import { useQueryClient } from "@tanstack/react-query";
import { FormProvider, useForm } from "react-hook-form";
import { Link, useNavigate } from "react-router";
import { toast } from "sonner";
import { z } from "zod";

import { BackLink } from "@/components/back-link";
import { FormSection, TextareaField, TextField } from "@/components/form/fields";
import { applyApiErrors, FormErrorSummary } from "@/components/form/form-errors";
import { PageHeader } from "@/components/page-header";
import { RequireAccess } from "@/components/require-access";
import { Button } from "@/components/ui/button";
import { useSubmit } from "@/lib/use-submit";

import { createRoleProfile, type RoleProfileInput } from "../api";

const schema = z.object({
  name: z.string().trim().min(1, "can't be blank").max(120, "is too long (maximum is 120 characters)"),
  description: z.string().trim(),
});

type Values = z.infer<typeof schema>;
const FIELDS = ["name", "description"] as const;

export default function RoleProfileNewPage() {
  return (
    <RequireAccess allowed={(me) => me.user.status === "active"}>
      <RoleProfileNew />
    </RequireAccess>
  );
}

function RoleProfileNew() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const create = useSubmit((data: RoleProfileInput) => createRoleProfile(queryClient, data));
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { name: "", description: "" },
  });

  const submit = form.handleSubmit(async (values) => {
    try {
      const role = await create.run({ name: values.name, description: values.description || null });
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
      <PageHeader
        title="New Role"
        subtitle="You become the role's first member. Skills, run settings, members and secrets are added on the next screen."
      />
      <FormErrorSummary error={create.error} subject="Role" />
      <FormProvider {...form}>
        <form onSubmit={submit} className="max-w-2xl space-y-6" noValidate>
          <FormSection title="Identity">
            <div className="space-y-5">
              <TextField control={form.control} name="name" label="Name" placeholder="Checkout team" />
              <TextareaField
                control={form.control}
                name="description"
                label="Description"
                hint="Optional. What the role is for and who should use it."
              />
            </div>
          </FormSection>
          <div className="flex items-center gap-3">
            <Button type="submit" disabled={form.formState.isSubmitting}>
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
