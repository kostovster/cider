import { useId, useRef, useState, type RefObject } from "react";
import { Navigate, useParams } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";

import type { UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { queries } from "@/lib/queries";
import { settingsSection } from "@/lib/settingsSections";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { UserKeysList } from "@/routes/admin/settings/users/UserKeysList";
import { SectionActions } from "@/routes/admin/settings/SettingsLayout";
import { UserAvatar } from "@/routes/admin/shell/user-block";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Form } from "@/components/ui/form";
import { KeyDialog } from "@/routes/admin/settings/users/KeyDialog";
import { UserFields, UserFormDialog } from "@/routes/admin/settings/users/user-form";
import { useUserEditor, type UserEditor } from "@/routes/admin/settings/users/useUserEditor";
import { AutoApproveInline, AutoApproveRow } from "@/routes/admin/settings/users/auto-approve";
import { useDeleteUser } from "@/routes/admin/settings/users/useDeleteUser";
import {
  factsLine,
  holdsKeys,
  keysWord,
  phoneLine,
  roleWord,
} from "@/routes/admin/settings/users/user-words";

const ACCESS_PATH = settingsSection("access").path;

function userPagePath(id: number): string {
  return `${ACCESS_PATH}/users/${id}`;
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
