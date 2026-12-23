import { useId, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";

import type { UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { queries } from "@/lib/queries";
import { settingsSection } from "@/lib/settingsSections";
import { useLayout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { SectionActions } from "@/routes/admin/settings/SettingsLayout";
import { AutoApproveInline } from "@/routes/admin/settings/users/auto-approve";
import { UserFormDialog } from "@/routes/admin/settings/users/user-form";
import { UserPaneBody } from "@/routes/admin/settings/users/UserPaneBody";
import { useUserEditor, type UserEditor } from "@/routes/admin/settings/users/useUserEditor";
import { factsLine, phoneLine } from "@/routes/admin/settings/users/user-words";
import { UserAvatar } from "@/routes/admin/shell/user-block";

function userPagePath(id: number): string {
  return `${settingsSection("access").path}/users/${id}`;
}

function InitialTile({ user }: { user: UserView }) {
  return <UserAvatar username={user.username} className="size-8 rounded-md lg:size-9" />;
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

/**
 * Settings › Access › Users: every account. From `lg` one row each, a household
 * row with its Auto-approve inline, Edit opening the account in place and Add
 * user a new one at the card's foot; below `lg` a list of pushed account pages.
 */
export function UsersGroup() {
  const desktop = useLayout() === "desktop";
  const me = useMe().data?.user.id;
  const users = useQuery(queries.users());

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
