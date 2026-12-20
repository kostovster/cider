/**
 * Change-password form. The server's only password rule is a non-empty password,
 * so the client asks for the current password, a non-empty new one that differs
 * from it, and a matching confirmation. A successful change revokes every session,
 * so the form resets itself to clean before `onChanged` sends the caller to the
 * login screen, which keeps the unsaved-changes guard out of the way.
 */
import { zodResolver } from "@hookform/resolvers/zod";
import { useForm } from "react-hook-form";
import { z } from "zod";

import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { useDirtyRegistration, type GuardId } from "@/components/primitives/unsaved-changes";
import { Button } from "@/components/ui/button";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import type { ChangePasswordRequest } from "@/lib/api";
import { cn } from "@/lib/utils";

const PASSWORD_GUARD: GuardId = "account.password";

const schema = z
  .object({
    current_password: z.string().min(1, "Enter your current password"),
    new_password: z.string().min(1, "Enter a new password"),
    confirm_password: z.string(),
  })
  .refine((v) => v.new_password !== v.current_password, {
    path: ["new_password"],
    message: "The new password must differ from the current one",
  })
  .refine((v) => v.confirm_password === v.new_password, {
    path: ["confirm_password"],
    message: "The passwords do not match",
  });

type PasswordValues = z.infer<typeof schema>;

const EMPTY: PasswordValues = { current_password: "", new_password: "", confirm_password: "" };

const FIELDS: ReadonlyArray<{
  name: keyof PasswordValues;
  label: string;
  autoComplete: string;
  deps: Array<keyof PasswordValues>;
}> = [
  {
    name: "current_password",
    label: "Current password",
    autoComplete: "current-password",
    deps: ["new_password"],
  },
  {
    name: "new_password",
    label: "New password",
    autoComplete: "new-password",
    deps: ["confirm_password"],
  },
  {
    name: "confirm_password",
    label: "Confirm new password",
    autoComplete: "new-password",
    deps: [],
  },
];

export interface ChangePasswordFormProps {
  submit: (body: ChangePasswordRequest) => Promise<void>;
  /** True for the caller's "wrong current password" error (a 401 from its client). */
  isAuthError: (err: unknown) => boolean;
  /** Runs after a successful change, once the form is clean again. */
  onChanged: () => void;
  /** Offers Cancel beside a primary Change password, for a form opened in place. */
  onCancel?: () => void;
}

export function ChangePasswordForm({
  submit,
  isAuthError,
  onChanged,
  onCancel,
}: ChangePasswordFormProps) {
  const form = useForm<PasswordValues>({ resolver: zodResolver(schema), defaultValues: EMPTY });
  const { isDirty, isSubmitting, errors } = form.formState;
  useDirtyRegistration(PASSWORD_GUARD, "Password", isDirty);

  const handlePasswordSubmit = async ({ current_password, new_password }: PasswordValues) => {
    try {
      await submit({ current_password, new_password });
    } catch (err) {
      if (isAuthError(err)) {
        form.setError(
          "current_password",
          { message: "Current password is incorrect" },
          { shouldFocus: true },
        );
      } else {
        form.setError("root", {
          message: err instanceof Error ? err.message : "Could not change the password.",
        });
      }
      return;
    }
    form.reset(EMPTY);
    onChanged();
  };

  return (
    <Form {...form}>
      <form
        className="flex flex-col gap-4"
        // handlePasswordSubmit turns every failure into a form error, so this never rejects.
        onSubmit={(event) => void form.handleSubmit(handlePasswordSubmit)(event)}
      >
        {/* From lg the three fields share their label, input and message rows, so a
            wrapped label never pushes its input below the other two. */}
        <div className="grid gap-4 lg:grid-cols-3 lg:gap-y-0">
          {FIELDS.map(({ name, label, autoComplete, deps }) => (
            <FormField
              key={name}
              control={form.control}
              name={name}
              rules={{ deps }}
              render={({ field }) => (
                <FormItem className="content-start lg:row-span-3 lg:grid-rows-subgrid lg:gap-y-0">
                  <FormLabel className="lg:mb-2 lg:self-end">{label}</FormLabel>
                  <FormControl>
                    <Input type="password" autoComplete={autoComplete} {...field} />
                  </FormControl>
                  <FormMessage className="lg:mt-2" />
                </FormItem>
              )}
            />
          ))}
        </div>
        {errors.root ? (
          <p role="alert" className="text-sm text-destructive">
            {errors.root.message}
          </p>
        ) : null}
        {onCancel === undefined ? (
          <div className="flex flex-col gap-2 lg:flex-row lg:items-center lg:gap-2">
            <Button
              type="submit"
              variant="outline"
              disabled={isSubmitting}
              className={cn(DESKTOP_ROW_ACTION, "max-lg:h-11 max-lg:text-body-m lg:self-start")}
            >
              {isSubmitting ? "Changing password…" : "Change password"}
            </Button>
            <p className="text-small text-muted-foreground">Signs you out on every device</p>
          </div>
        ) : (
          <div className="flex items-center justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={isSubmitting}
              className={DESKTOP_ROW_ACTION}
              onClick={onCancel}
            >
              Cancel
            </Button>
            <Button type="submit" disabled={isSubmitting} className={DESKTOP_ROW_ACTION}>
              {isSubmitting ? "Changing password…" : "Change password"}
            </Button>
          </div>
        )}
      </form>
    </Form>
  );
}
