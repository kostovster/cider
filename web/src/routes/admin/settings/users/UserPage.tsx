import { useId, useRef, useState, type RefObject } from "react";
import { Navigate, useParams } from "react-router";
import { useQuery } from "@tanstack/react-query";

import type { UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { queries } from "@/lib/queries";
import { settingsSection } from "@/lib/settingsSections";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { QueryBand } from "@/components/blocks/query-band";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { RowError } from "@/components/primitives/row-error";
import { Skeleton } from "@/components/ui/skeleton";
import { AutoApproveRow } from "@/routes/admin/settings/users/auto-approve";
import { KeyDialog } from "@/routes/admin/settings/users/KeyDialog";
import { useDeleteUser } from "@/routes/admin/settings/users/useDeleteUser";
import { UserFormDialog } from "@/routes/admin/settings/users/user-form";
import { UserKeysList } from "@/routes/admin/settings/users/UserKeysList";
import { holdsKeys, keysWord, roleWord } from "@/routes/admin/settings/users/user-words";

const ACCESS_PATH = settingsSection("access").path;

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
  const users = useQuery(queries.users());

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
