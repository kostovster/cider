import { Controller, type UseFormReturn } from "react-hook-form";

import type { UserView } from "@/lib/api";
import { cn } from "@/lib/utils";
import { TextField } from "@/components/blocks/text-field";
import { SegmentedControl } from "@/components/primitives/segmented-control";
import { Button } from "@/components/ui/button";
import { Form } from "@/components/ui/form";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useUserEditor, type UserFormValues } from "@/routes/admin/settings/users/useUserEditor";

type Role = "admin" | "user";

const ROLE_OPTIONS: ReadonlyArray<{ value: Role; label: string; description: string }> = [
  { value: "user", label: "Household", description: "Household uses the request portal only." },
  { value: "admin", label: "Admin", description: "Admin manages cider and every setting." },
];

// A service account's role is read-only: it never signs in.
export function UserFields({
  form,
  editing,
  className,
}: {
  form: UseFormReturn<UserFormValues>;
  editing: UserView | null;
  className?: string;
}) {
  const service = editing?.service_account === true;
  return (
    <div className={cn("grid gap-4", className)}>
      <TextField control={form.control} name="username" label="Username" autoComplete="off" />
      {service ? (
        <div className="flex flex-col gap-1.5">
          <span className="text-body font-medium">Role</span>
          <span className="flex min-h-9 items-center text-body">
            Service account · never signs in
          </span>
        </div>
      ) : (
        <>
          <TextField
            control={form.control}
            name="password"
            label={editing === null ? "Password" : "New password"}
            type="password"
            autoComplete="new-password"
            placeholder={editing === null ? undefined : "Leave blank to keep it"}
          />
          <div className="flex flex-col gap-2 lg:col-span-2">
            <span className="text-body font-medium">Role</span>
            <Controller
              control={form.control}
              name="role"
              render={({ field }) => (
                <SegmentedControl
                  label="Role"
                  value={field.value}
                  onValueChange={field.onChange}
                  options={ROLE_OPTIONS}
                />
              )}
            />
          </div>
        </>
      )}
    </div>
  );
}

export function UserFormDialog({
  editing,
  onClose,
}: {
  editing: UserView | null;
  onClose: () => void;
}) {
  const editor = useUserEditor({
    idle: editing === null ? { seed: "new" } : { stored: editing },
    onClosed: onClose,
  });
  const { form } = editor;

  return (
    <>
      <Dialog
        open
        onOpenChange={(open) => {
          if (!open) {
            editor.requestClose();
          }
        }}
      >
        <DialogContent
          scrollBody
          aria-describedby={undefined}
          {...editor.dialogContentProps}
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            form.setFocus("username");
          }}
        >
          <DialogHeader>
            <DialogTitle>{editing === null ? "Add user" : `Edit ${editing.username}`}</DialogTitle>
          </DialogHeader>
          <Form {...form}>
            <form noValidate className="gap-4" onSubmit={(event) => void editor.handleSave(event)}>
              <DialogBody className="flex flex-col gap-4">
                <UserFields form={form} editing={editing} />
                {editor.error ? (
                  <p role="alert" className="text-sm text-destructive">
                    {editor.error}
                  </p>
                ) : null}
              </DialogBody>
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={editor.saving}
                  onClick={editor.requestClose}
                >
                  Cancel
                </Button>
                <Button type="submit" disabled={editor.saving}>
                  {editing === null ? "Create user" : "Save changes"}
                </Button>
              </DialogFooter>
            </form>
          </Form>
        </DialogContent>
      </Dialog>
      {editor.discardDialog}
    </>
  );
}
