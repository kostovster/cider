import { useId, useRef, useState, type RefObject } from "react";
import { Navigate, useParams } from "react-router";
import { Controller, useForm, type UseFormReturn } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Plus } from "lucide-react";
import { toast } from "sonner";

import { api, ApiError, errorMessage, type UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { formatRole } from "@/lib/format";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { useAutosaveSwitch } from "@/hooks/useAutosaveSwitch";
import { useLayout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { usePaneEditor, type EditorTarget } from "@/components/blocks/connection-editor";
import { QueryBand } from "@/components/blocks/query-band";
import { RevealOnceStep, revealLockProps } from "@/components/blocks/reveal-once-dialog";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { SettingsSwitchRow, SwitchSaveStatus } from "@/components/blocks/settings-switch-row";
import { TextField } from "@/components/blocks/text-field";
import { useConfirmDialog, type ConfirmOptions } from "@/components/primitives/confirm-dialog";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { SegmentedControl } from "@/components/primitives/segmented-control";
import { UserKeysList } from "@/routes/admin/settings/groups/UserKeysList";
import { SectionActions } from "@/routes/admin/settings/SettingsLayout";
import { settingsSection } from "@/routes/admin/settings/sections";
import { UserAvatar } from "@/routes/admin/shell/user-block";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Form } from "@/components/ui/form";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

const ACCESS_PATH = settingsSection("access").path;

function userPagePath(id: number): string {
  return `${ACCESS_PATH}/users/${id}`;
}

type Role = "admin" | "user";

const ROLE_OPTIONS: ReadonlyArray<{ value: Role; label: string; description: string }> = [
  { value: "user", label: "Household", description: "Household uses the request portal only." },
  { value: "admin", label: "Admin", description: "Admin manages cider and every setting." },
];

const USER_FORM = z
  .object({
    username: z.string().trim().min(1, "Enter a username"),
    password: z.string(),
    role: z.enum(["user", "admin"]),
    // A new account needs a password; an edit keeps the stored one when blank.
    creating: z.boolean(),
  })
  .superRefine((values, ctx) => {
    if (values.creating && values.password === "") {
      ctx.addIssue({ code: "custom", message: "Enter a password", path: ["password"] });
    }
  });

type UserFormValues = z.input<typeof USER_FORM>;

const USER_RESOLVER = zodResolver(USER_FORM);

function userDefaults(editing: UserView | null): UserFormValues {
  return {
    username: editing?.username ?? "",
    password: "",
    role: editing?.role === "admin" ? "admin" : "user",
    creating: editing === null,
  };
}

const keyFormSchema = z.object({ name: z.string().trim().min(1, "Enter a key name") });

type KeyFormValues = z.input<typeof keyFormSchema>;

type UserTarget = EditorTarget<UserView, "new">;

function useUserEditor({
  listed,
  idle,
  onClosed,
}: {
  listed?: readonly UserView[];
  idle?: UserTarget;
  onClosed?: () => void;
}) {
  return usePaneEditor<UserFormValues, UserView, "new">({
    resolver: USER_RESOLVER,
    defaults: (target) => userDefaults(target?.stored ?? null),
    guardId: () => "access.users",
    guardLabel: (target) =>
      target?.stored === undefined ? "Add user" : `User ${target.stored.username}`,
    create: async ({ username, password, role }) => {
      const saved = await api.createUser({ username, password, role });
      toast.success(`Created ${saved.username}`);
    },
    update: async ({ username, password, role }, stored) => {
      const saved = await api.updateUser(stored.id, {
        username,
        ...(stored.service_account ? {} : { role }),
        ...(password === "" ? {} : { password }),
      });
      toast.success(`Updated ${saved.username}`);
    },
    listKey: queryKeys.users(),
    saveFailed: (stored) =>
      stored === undefined ? "Could not create the user." : "Could not update the user.",
    listed,
    ...(idle === undefined ? {} : { idle }),
    ...(onClosed === undefined ? {} : { onClosed }),
  });
}

type UserEditor = ReturnType<typeof useUserEditor>;

// A service account's role is read-only: it never signs in.
function UserFields({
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

function UserFormDialog({ editing, onClose }: { editing: UserView | null; onClose: () => void }) {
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

function KeyDialog({ user, onClose }: { user: UserView; onClose: () => void }) {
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
              onSubmit={form.handleSubmit((values) => create.mutate(values))}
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

function keysWord(count: number): string {
  return count === 0 ? "None" : `${count} ${count === 1 ? "key" : "keys"}`;
}

function apiKeyCount(count: number): string {
  return `${count} API ${count === 1 ? "key" : "keys"}`;
}

function roleWord(user: UserView): string {
  return user.service_account ? "Service account" : formatRole(user.role);
}

// The server mints API keys for admin accounts only; a service account is one.
function holdsKeys(user: UserView): boolean {
  return user.service_account || user.role === "admin";
}

function factsLine(user: UserView): string {
  return user.api_key_count > 0
    ? `${roleWord(user)} · ${apiKeyCount(user.api_key_count)}`
    : roleWord(user);
}

function phoneLine(user: UserView, you: boolean): string {
  const extra = you
    ? "You"
    : isHousehold(user)
      ? user.auto_approve
        ? "auto-approve"
        : null
      : user.api_key_count > 0
        ? keysWord(user.api_key_count)
        : null;
  return extra === null ? roleWord(user) : `${roleWord(user)} · ${extra}`;
}

function deleteConfirm(username: string, keyCount: number): ConfirmOptions {
  return keyCount === 0
    ? {
        title: `Delete user “${username}”?`,
        description: "This cannot be undone.",
        confirmLabel: "Delete user",
      }
    : {
        title: `Delete user “${username}” and revoke ${apiKeyCount(keyCount)}?`,
        description: "Anything using those keys stops working immediately. This cannot be undone.",
        confirmLabel: "Delete and revoke keys",
      };
}

async function accepted(
  confirm: (options: ConfirmOptions) => Promise<unknown>,
  options: ConfirmOptions,
): Promise<boolean> {
  try {
    await confirm(options);
    return true;
  } catch {
    return false;
  }
}

function useDeleteUser(user: UserView) {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const [error, setError] = useState<unknown>(null);
  const remove = useMutation({
    mutationFn: (revokeKeys: boolean) => api.deleteUser(user.id, revokeKeys),
  });

  // The listed count can be stale, so the cascade is never sent blind: a 409
  // carries the server's count, and a count other than the one just confirmed
  // is named again before anything is revoked.
  const deleteRevokingKeys = async (confirmedKeys: number, err: unknown): Promise<boolean> => {
    // A 409 without a key count is some other conflict, never a key block.
    if (!(err instanceof ApiError && err.status === 409 && err.apiKeyCount !== undefined)) {
      setError(err);
      return false;
    }
    const ownedKeys = err.apiKeyCount;
    if (
      ownedKeys !== confirmedKeys &&
      !(await accepted(confirm, deleteConfirm(user.username, ownedKeys)))
    ) {
      return false;
    }
    try {
      await remove.mutateAsync(true);
      return true;
    } catch (retryErr) {
      setError(retryErr);
      return false;
    }
  };

  const run = async () => {
    setError(null);
    const confirmedKeys = user.api_key_count;
    if (!(await accepted(confirm, deleteConfirm(user.username, confirmedKeys)))) {
      return;
    }
    try {
      await remove.mutateAsync(false);
    } catch (err) {
      if (!(await deleteRevokingKeys(confirmedKeys, err))) {
        return;
      }
    }
    toast.success(`Deleted ${user.username}`);
    // Fire-and-forget is safe: a failed refetch surfaces in the list's error state.
    void queryClient.invalidateQueries({ queryKey: queryKeys.users() });
  };

  return { run, pending: remove.isPending, error, dialog };
}

function useAutoApprove(user: UserView) {
  const id = `user-${user.id}-auto-approve`;
  const label = `Auto-approve requests from ${user.username}`;
  const state = useAutosaveSwitch<UserView[]>({
    id,
    label,
    rowKey: queryKeys.users(),
    // `some`, not `find(...)!`: the cache can drop a deleted account one render
    // before the list that owns this row unmounts it.
    read: (users) => users.some((cached) => cached.id === user.id && cached.auto_approve),
    persist: {
      kind: "partial",
      write: (next) => api.updateUser(user.id, { auto_approve: next }),
    },
  });
  return { id, label, state };
}

function AutoApproveInline({ user }: { user: UserView }) {
  const { id, label, state } = useAutoApprove(user);
  return (
    <div className="flex flex-col items-end gap-0.5">
      <div className="flex items-center gap-2.5">
        <label htmlFor={id} aria-hidden className="text-small">
          Auto-approve
        </label>
        <Switch
          id={id}
          checked={state.checked ?? false}
          disabled={state.disabled}
          onCheckedChange={state.onCheckedChange}
          aria-label={label}
        />
      </div>
      <SwitchSaveStatus state={state} quiet className="text-small" />
      {state.confirmDialog}
    </div>
  );
}

function AutoApproveRow({ user, className }: { user: UserView; className?: string }) {
  const { id, state } = useAutoApprove(user);
  return (
    <div className={className}>
      <SettingsSwitchRow id={id} label="Auto-approve requests" state={state} />
    </div>
  );
}

function InitialTile({ user }: { user: UserView }) {
  return <UserAvatar username={user.username} className="size-8 rounded-md lg:size-9" />;
}

function UserPaneBody({ pane, user }: { pane: UserEditor; user: UserView | null }) {
  const [minting, setMinting] = useState(false);
  const keysId = useId();
  const formId = useId();
  const newKey = useRef<HTMLButtonElement>(null);
  // Only the fields sit in the form: the keys' Revoke and the dialogs it opens
  // must never submit the account.
  return (
    <div className="flex flex-col gap-4 px-4 pb-4 lg:pl-16">
      <Form {...pane.form}>
        <form id={formId} noValidate onSubmit={(event) => void pane.handleSave(event)}>
          <UserFields form={pane.form} editing={user} className="lg:grid-cols-2" />
        </form>
      </Form>
      {user !== null && isHousehold(user) ? <AutoApproveRow user={user} /> : null}
      {user !== null && holdsKeys(user) ? (
        <section aria-labelledby={`${keysId}-title`} className="flex flex-col gap-2">
          <h3 id={`${keysId}-title`} className="text-body font-medium">
            API keys
          </h3>
          {user.api_key_count === 0 ? null : (
            <UserKeysList id={keysId} user={user} revokedFocus={() => newKey.current} />
          )}
          <div className="flex items-center gap-3">
            {user.api_key_count === 0 ? (
              <span className="text-body text-muted-foreground">None</span>
            ) : null}
            <Button
              ref={newKey}
              type="button"
              variant="outline"
              className={DESKTOP_ROW_ACTION}
              onClick={() => setMinting(true)}
            >
              <Plus aria-hidden />
              New API key
            </Button>
          </div>
        </section>
      ) : null}
      {pane.error ? (
        <p role="alert" className="text-small text-status-failed">
          {pane.error}
        </p>
      ) : null}
      <div className="flex items-center justify-between gap-4">
        {user === null ? <span /> : <DeleteUserButton user={user} />}
        <div className="flex items-center gap-2">
          <Button
            type="button"
            variant="outline"
            className={DESKTOP_ROW_ACTION}
            disabled={pane.saving}
            onClick={pane.requestClose}
          >
            Cancel
          </Button>
          <Button type="submit" form={formId} className={DESKTOP_ROW_ACTION} disabled={pane.saving}>
            {user === null ? "Create user" : "Save changes"}
          </Button>
        </div>
      </div>
      {minting && user !== null ? (
        <KeyDialog user={user} onClose={() => setMinting(false)} />
      ) : null}
    </div>
  );
}

function DeleteUserButton({ user }: { user: UserView }) {
  const remove = useDeleteUser(user);
  return (
    <div className="flex min-w-0 flex-col items-start gap-1">
      <Button
        type="button"
        variant="ghost"
        className="h-9 px-0 text-body font-medium text-status-failed hover:bg-transparent hover:text-status-failed"
        disabled={remove.pending}
        // Fire-and-forget is safe: the delete catches every failure and shows it here.
        onClick={() => void remove.run()}
      >
        Delete user
      </Button>
      {remove.error ? (
        <RowError error={remove.error} fallback="Could not delete the user." />
      ) : null}
      {remove.dialog}
    </div>
  );
}

function UserRow({ user, you, pane }: { user: UserView; you: boolean; pane: UserEditor }) {
  const open = pane.isOpen(user.id);
  const paneId = useId();
  return (
    <li data-testid="user-row">
      <SettingsRow
        leading={<InitialTile user={user} />}
        title={user.username}
        {...(you ? { tag: "You" } : {})}
        detail={factsLine(user)}
        actions={
          <>
            {isHousehold(user) && !open ? <AutoApproveInline user={user} /> : null}
            <Button
              type="button"
              variant={open ? "ghost" : "outline"}
              className={DESKTOP_ROW_ACTION}
              aria-expanded={open}
              aria-controls={open ? paneId : undefined}
              aria-label={`${open ? "Close" : "Edit"} ${user.username}`}
              onClick={open ? pane.requestClose : () => pane.open({ stored: user })}
            >
              {open ? "Close" : "Edit"}
            </Button>
          </>
        }
      />
      {open ? (
        <div id={paneId} role="group" aria-label={`Edit ${user.username}`}>
          <UserPaneBody pane={pane} user={user} />
        </div>
      ) : null}
    </li>
  );
}

function UsersRows({ users, me }: { users: readonly UserView[]; me: number | undefined }) {
  const pane = useUserEditor({ listed: users });
  const newId = useId();
  return (
    <>
      <SectionActions>
        <Button
          variant="outline"
          className={DESKTOP_ROW_ACTION}
          onClick={() => pane.open({ seed: "new" })}
        >
          <Plus aria-hidden />
          Add user
        </Button>
      </SectionActions>
      <ul role="list" aria-label="Users" className={SETTINGS_CARD}>
        {users.map((user) => (
          <UserRow key={user.id} user={user} you={user.id === me} pane={pane} />
        ))}
        {pane.target?.seed === "new" ? (
          <li>
            <div role="group" aria-labelledby={newId} className="flex flex-col gap-4 pt-4">
              <h3 id={newId} className="pl-4 text-body font-medium lg:pl-16">
                New user
              </h3>
              <UserPaneBody pane={pane} user={null} />
            </div>
          </li>
        ) : null}
      </ul>
      {pane.discardDialog}
    </>
  );
}

function UsersList({ users, me }: { users: readonly UserView[]; me: number | undefined }) {
  return (
    <ul role="list" aria-label="Users" className={SETTINGS_CARD}>
      {users.map((user) => (
        <li key={user.id} data-testid="user-row">
          <SettingsRow
            leading={<InitialTile user={user} />}
            title={user.username}
            detail={phoneLine(user, user.id === me)}
            to={userPagePath(user.id)}
          />
        </li>
      ))}
    </ul>
  );
}

function PhoneAddUser() {
  const [creating, setCreating] = useState(false);
  return (
    <>
      <SectionActions>
        <Button
          variant="ghost"
          size="icon"
          aria-label="Add user"
          className="size-11 text-link hover:text-link"
          onClick={() => setCreating(true)}
        >
          <Plus aria-hidden className="size-6" />
        </Button>
      </SectionActions>
      {creating ? <UserFormDialog editing={null} onClose={() => setCreating(false)} /> : null}
    </>
  );
}

function useUsers() {
  return useQuery(queries.users());
}

/**
 * Settings › Access › Users: every account. From `lg` one row each, a household
 * row with its Auto-approve inline, Edit opening the account in place and Add
 * user a new one at the card's foot; below `lg` a list of pushed account pages.
 */
export function UsersGroup() {
  const desktop = useLayout() === "desktop";
  const me = useMe().data?.user.id;
  const users = useUsers();

  return (
    <SettingsGroup
      anchor="users"
      drawn
      {...(desktop
        ? {
            title: "Users",
            description: "Who signs in, and whose requests skip your approval.",
            ...(users.data === undefined ? {} : { count: users.data.length }),
          }
        : { label: "Users" })}
    >
      {desktop ? null : <PhoneAddUser />}
      <QueryBand
        query={users}
        loading={<Skeleton aria-hidden className="h-40 w-full rounded-lg" />}
        title="Couldn't load users"
        fallbackMessage="Failed to load users."
      >
        {(list) =>
          list.length === 0 ? (
            <p className="text-small text-muted-foreground">No accounts yet.</p>
          ) : desktop ? (
            <UsersRows users={list} me={me} />
          ) : (
            <UsersList users={list} me={me} />
          )
        }
      </QueryBand>
    </SettingsGroup>
  );
}

const PHONE_ACTION_ROW =
  "flex min-h-14 w-full items-center px-4 py-2.5 text-left text-body-m font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:opacity-50";

function KeyValueRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex min-h-14 items-center justify-between gap-4 px-4 py-2.5 text-body-m">
      <span>{label}</span>
      <span className="truncate text-muted-foreground">{value}</span>
    </div>
  );
}

function PhoneActions({
  user,
  firstAction,
}: {
  user: UserView;
  firstAction: RefObject<HTMLButtonElement | null>;
}) {
  const [open, setOpen] = useState<"edit" | "key" | null>(null);
  const remove = useDeleteUser(user);
  return (
    <>
      <div className={SETTINGS_CARD}>
        <button
          ref={firstAction}
          type="button"
          onClick={() => setOpen("edit")}
          className={cn(PHONE_ACTION_ROW, "text-link")}
        >
          Edit user
        </button>
        {holdsKeys(user) ? (
          <button
            type="button"
            onClick={() => setOpen("key")}
            className={cn(PHONE_ACTION_ROW, "text-link")}
          >
            New API key
          </button>
        ) : null}
        <button
          type="button"
          disabled={remove.pending}
          // Fire-and-forget is safe: the delete catches every failure and shows it below.
          onClick={() => void remove.run()}
          className={cn(PHONE_ACTION_ROW, "text-status-failed")}
        >
          Delete user
        </button>
      </div>
      {remove.error ? (
        <RowError error={remove.error} fallback="Could not delete the user." />
      ) : null}
      {open === "edit" ? <UserFormDialog editing={user} onClose={() => setOpen(null)} /> : null}
      {open === "key" ? <KeyDialog user={user} onClose={() => setOpen(null)} /> : null}
      {remove.dialog}
    </>
  );
}

function UserPageBody({ user, you }: { user: UserView; you: boolean }) {
  const keysId = useId();
  const firstAction = useRef<HTMLButtonElement | null>(null);

  return (
    <div className="flex flex-col gap-4">
      <PageHeader title={user.username} back={{ label: "Access", to: ACCESS_PATH }} />
      <div className={SETTINGS_CARD}>
        <KeyValueRow label="Role" value={you ? `${roleWord(user)} · You` : roleWord(user)} />
        {isHousehold(user) ? <AutoApproveRow user={user} className="px-4 py-2.5" /> : null}
        {user.api_key_count === 0 ? <KeyValueRow label="API keys" value={keysWord(0)} /> : null}
      </div>
      {user.api_key_count > 0 ? (
        <section aria-labelledby={`${keysId}-title`} className="flex flex-col gap-2">
          <h2 id={`${keysId}-title`} className="text-small font-semibold text-muted-foreground">
            API keys
          </h2>
          <UserKeysList id={keysId} user={user} revokedFocus={() => firstAction.current} />
        </section>
      ) : null}
      <PhoneActions user={user} firstAction={firstAction} />
    </div>
  );
}

/** One account's page below `lg`: its role, auto-approve, API keys and actions. From `lg` the Access rows hold them. */
export function UserPage() {
  const desktop = useLayout() === "desktop";
  const { id } = useParams();
  const me = useMe().data?.user.id;
  const users = useUsers();

  if (desktop) {
    return <Navigate to={ACCESS_PATH} replace />;
  }
  return (
    <QueryBand
      query={users}
      loading={<Skeleton aria-hidden className="h-40 w-full rounded-lg" />}
      title="Couldn't load this account"
      fallbackMessage="Failed to load users."
    >
      {(list) => {
        const user = list.find((candidate) => String(candidate.id) === id);
        // A deleted account's page goes back to the list.
        return user === undefined ? (
          <Navigate to={ACCESS_PATH} replace />
        ) : (
          <UserPageBody user={user} you={user.id === me} />
        );
      }}
    </QueryBand>
  );
}
