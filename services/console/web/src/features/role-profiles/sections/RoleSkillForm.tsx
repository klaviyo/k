import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { Link } from "react-router";
import { z } from "zod";

import { ErrorAlert } from "@/components/alerts";
import { TextareaField, TextField } from "@/components/form/fields";
import { applyApiErrors } from "@/components/form/form-errors";
import { Button } from "@/components/ui/button";
import { errorMessage } from "@/lib/api";

import type { RoleOwnedSkill, RoleSkillInput } from "../api";

const schema = z.object({
  name: z.string().trim().min(1, "can't be blank").max(64, "is too long (maximum is 64 characters)"),
  description: z.string().trim().min(1, "can't be blank").max(1024, "is too long (maximum is 1024 characters)"),
  instructions: z.string().trim().min(1, "can't be blank"),
});

type Values = z.infer<typeof schema>;
const FIELDS = ["name", "description", "instructions"] as const;

interface RoleSkillFormProps {
  /** The skill being edited; absent when creating one. */
  skill?: RoleOwnedSkill;
  /** Persist; throw the ApiError to show it on the form. */
  onSubmit: (input: RoleSkillInput) => Promise<void>;
  cancelTo: string;
}

/** A skill that belongs to a role: there is nobody to share it with and nowhere to list it. */
export function RoleSkillForm({ skill, onSubmit, cancelTo }: RoleSkillFormProps) {
  const form = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: {
      name: skill?.name ?? "",
      description: skill?.description ?? "",
      instructions: skill?.instructions ?? "# Instructions",
    },
  });
  const serverError = form.formState.errors.root?.server?.message;

  const submit = form.handleSubmit(async (values) => {
    try {
      await onSubmit(skill ? { ...values, lock_version: skill.lock_version } : values);
    } catch (error) {
      applyApiErrors(form.setError, error, FIELDS);
      form.setError("root.server", { type: "server", message: errorMessage(error) });
    }
  });

  return (
    <form onSubmit={submit} className="max-w-5xl space-y-6 rounded-xl border bg-card p-6 shadow-xs" noValidate>
      {serverError && <ErrorAlert>{serverError}</ErrorAlert>}
      <div className="grid gap-5 lg:grid-cols-2">
        <TextField
          control={form.control}
          name="name"
          label="Name"
          placeholder="incident-triage"
          autoComplete="off"
          hint="Unique across all skills. Use lowercase letters, numbers, and hyphens."
        />
        <TextField
          control={form.control}
          name="description"
          label="Description"
          placeholder="What this skill does and when the agent should use it"
          hint="The agent uses this description to decide when the skill applies."
        />
      </div>
      <TextareaField control={form.control} name="instructions" label="Instructions" rows={18} className="font-mono" />
      <div className="flex items-center gap-3">
        <Button type="submit" disabled={form.formState.isSubmitting}>
          {skill ? "Save skill" : "Create skill"}
        </Button>
        <Button asChild variant="secondary">
          <Link to={cancelTo}>Cancel</Link>
        </Button>
      </div>
    </form>
  );
}
