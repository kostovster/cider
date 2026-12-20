import type { ReactNode } from "react";
import type { FieldPathByValue, FieldValues, UseFormReturn } from "react-hook-form";
import { useMutation, useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";

import { errorMessage } from "@/lib/api";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";

interface ProfileDialogProps<T extends FieldValues> {
  form: UseFormReturn<T>;
  name: FieldPathByValue<T, string>;
  creating: boolean;
  idPrefix: string;
  namePlaceholder: string;
  title: string;
  description: ReactNode;
  guard: { id: GuardId; label: string };
  noun: string;
  listKey: QueryKey;
  submit: (values: T) => Promise<unknown>;
  className?: string;
  onClose: () => void;
  onCloseAutoFocus?: ((e: Event) => void) | undefined;
  onDelete?: (() => void) | undefined;
  children: ReactNode;
}

/**
 * A profile's create or edit dialog: its name, then `children`, the save's refused message, and
 * Delete (with `onDelete`, closing the dialog first), Cancel and Save. A save toasts "<noun>
 * created" or "<noun> saved" and re-reads `listKey`; closing a dirty form asks first.
 */
export function ProfileDialog<T extends FieldValues>({
  form,
  name,
  creating,
  idPrefix,
  namePlaceholder,
  title,
  description,
  guard: { id: guardId, label: guardLabel },
  noun,
  listKey,
  submit,
  className,
  onClose,
  onCloseAutoFocus,
  onDelete,
  children,
}: ProfileDialogProps<T>) {
  const queryClient = useQueryClient();
  const guard = useGuardedClose({ isDirty: form.formState.isDirty, onClose, guardId, guardLabel });
  const save = useMutation({
    mutationFn: submit,
    onSuccess: () => {
      toast.success(creating ? `${noun} created` : `${noun} saved`);
      // Fire-and-forget is safe: a failed refetch surfaces in the list's error state.
      void queryClient.invalidateQueries({ queryKey: listKey });
      onClose();
    },
  });
  const error =
    save.error === null
      ? null
      : errorMessage(
          save.error,
          creating ? "Could not create the profile." : "Could not save the profile.",
        );
  const nameError = form.getFieldState(name, form.formState).error?.message;

  return (
    <>
      <Dialog
        open
        onOpenChange={(open) => {
          if (!save.isPending) {
            guard.onOpenChange(open);
          }
        }}
      >
        <DialogContent
          scrollBody
          data-visual-scope
          className={className}
          {...(save.isPending ? {} : guard.contentProps)}
          onCloseAutoFocus={onCloseAutoFocus}
        >
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>{description}</DialogDescription>
          </DialogHeader>
          <form
            noValidate
            className="gap-4"
            onSubmit={form.handleSubmit((values) => save.mutate(values))}
          >
            <DialogBody className="flex flex-col gap-4">
              <div className="flex flex-col gap-1.5">
                <Label htmlFor={`${idPrefix}-name`}>Name</Label>
                <Input
                  id={`${idPrefix}-name`}
                  autoComplete="off"
                  placeholder={namePlaceholder}
                  aria-invalid={nameError ? true : undefined}
                  aria-describedby={nameError ? `${idPrefix}-name-error` : undefined}
                  {...form.register(name)}
                />
                {nameError ? (
                  <p id={`${idPrefix}-name-error`} className="text-[12px] text-status-failed">
                    {nameError}
                  </p>
                ) : null}
              </div>

              {children}

              {error ? (
                <p role="alert" className="text-sm text-destructive">
                  {error}
                </p>
              ) : null}
            </DialogBody>
            <DialogFooter>
              {onDelete === undefined ? null : (
                <Button
                  type="button"
                  variant="ghost"
                  className="text-status-failed max-lg:h-11 sm:mr-auto"
                  disabled={save.isPending}
                  onClick={() => {
                    onClose();
                    onDelete();
                  }}
                >
                  Delete
                </Button>
              )}
              <Button
                type="button"
                variant="outline"
                className="max-lg:h-11"
                disabled={save.isPending}
                onClick={guard.requestClose}
              >
                Cancel
              </Button>
              <Button
                type="submit"
                className="max-lg:h-11"
                disabled={save.isPending || (!creating && !form.formState.isDirty)}
              >
                {save.isPending
                  ? creating
                    ? "Creating…"
                    : "Saving…"
                  : creating
                    ? "Create profile"
                    : "Save changes"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
      {guard.discardDialog}
    </>
  );
}
