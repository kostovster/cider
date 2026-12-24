import { useState } from "react";
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { useMutation, useQueryClient } from "@tanstack/react-query";

import { api, errorMessage, type UserView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { RevealOnceStep, revealLockProps } from "@/components/blocks/reveal-once-dialog";
import { TextField } from "@/components/blocks/text-field";
import { Button } from "@/components/ui/button";
import { Form } from "@/components/ui/form";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

const keyFormSchema = z.object({ name: z.string().trim().min(1, "Enter a key name") });

type KeyFormValues = z.input<typeof keyFormSchema>;

export function KeyDialog({ user, onClose }: { user: UserView; onClose: () => void }) {
  const queryClient = useQueryClient();
  const [secret, setSecret] = useState<string | null>(null);
  const form = useForm<KeyFormValues>({
    resolver: zodResolver(keyFormSchema),
    defaultValues: { name: "" },
  });

  const create = useMutation({
    mutationFn: ({ name }: KeyFormValues) => api.createUserKey(user.id, { name }),
    onSuccess: (created) => {
      setSecret(created.key);
      // Fire-and-forget is safe: a failed refetch surfaces in the list's error state.
      void queryClient.invalidateQueries({ queryKey: queryKeys.users() });
      void queryClient.invalidateQueries({ queryKey: queryKeys.userKeys(user.id) });
    },
  });
  const error =
    create.error === null ? null : errorMessage(create.error, "Could not create the key.");

  // The server mints the key the moment the request lands, so closing while it
  // is in flight would orphan a key whose plaintext nobody ever sees.
  const locked = secret !== null || create.isPending;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !locked) {
          onClose();
        }
      }}
    >
      <DialogContent aria-describedby={undefined} {...(locked ? revealLockProps : {})}>
        <DialogHeader>
          <DialogTitle>API key for {user.username}</DialogTitle>
        </DialogHeader>
        {secret === null ? (
          <Form {...form}>
            <form
              noValidate
              className="flex flex-col gap-4"
              // create.mutate shows its own failure in the dialog, so handleSubmit never rejects.
              onSubmit={(event) => void form.handleSubmit((values) => create.mutate(values))(event)}
            >
              <TextField
                control={form.control}
                name="name"
                label="Key name"
                autoComplete="off"
                placeholder="home-assistant"
              />
              {error ? (
                <p role="alert" className="text-sm text-destructive">
                  {error}
                </p>
              ) : null}
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={create.isPending}
                  onClick={onClose}
                >
                  Cancel
                </Button>
                <Button type="submit" disabled={create.isPending}>
                  Create key
                </Button>
              </DialogFooter>
            </form>
          </Form>
        ) : (
          <RevealOnceStep secretLabel="API key" secret={secret} onAcknowledge={onClose} />
        )}
      </DialogContent>
    </Dialog>
  );
}
