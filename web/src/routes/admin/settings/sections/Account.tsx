import { useId } from "react";
import { Navigate } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Laptop, Lock, Smartphone, Tablet, type LucideIcon } from "lucide-react";
import { toast } from "sonner";

import { ChangePasswordForm } from "@/components/blocks/change-password-form";
import { EditPaneButton, RowSection } from "@/components/blocks/edit-pane";
import { useEditPane, usePaneToggle } from "@/components/blocks/edit-pane-state";
import { AppearanceCard } from "@/components/blocks/appearance-card";
import { useUnsavedChanges } from "@/components/primitives/unsaved-changes";
import { formatRole } from "@/lib/format";
import { UserAvatar } from "@/routes/admin/shell/user-block";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { usePasswordChanged } from "@/hooks/usePasswordChanged";
import { api, ApiError, type ChangePasswordRequest, type SessionView } from "@/lib/api";
import { describeDevice, type DeviceKind } from "@/lib/device";
import { formatClock, formatUnixDayMonth, isToday } from "@/lib/format";
import { ADMIN_HOME } from "@/lib/pages";
import { queryKeys } from "@/lib/queryKeys";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { THIS_DEVICE } from "@/lib/status/chip";
import { cn } from "@/lib/utils";
import { PhoneHeaderAction } from "@/routes/admin/settings/phone-header-action";
import { useLoggedOut, useLogout } from "@/routes/admin/shell/logout";

const UNAUTHORIZED = 401;
const ACCOUNT_PATH = settingsSection("account").path;
const PASSWORD_PATH = `${ACCOUNT_PATH}/password`;

const DEVICE_ICON: Readonly<Record<DeviceKind, LucideIcon>> = {
  phone: Smartphone,
  tablet: Tablet,
  computer: Laptop,
};

const isAuthError = (err: unknown): boolean =>
  err instanceof ApiError && err.status === UNAUTHORIZED;

function useChangePassword(): (body: ChangePasswordRequest) => Promise<void> {
  const queryClient = useQueryClient();
  return async (body) => {
    try {
      await api.changePassword(body);
    } catch (err) {
      // `/api/me/password` is on the auth surface, so its 401 skips the global
      // session-expiry handler, and a wrong current password answers 401 too.
      // Re-check identity first: an expired session then drops to RequireAdmin's
      // login screen instead of reading as a wrong password.
      if (isAuthError(err)) {
        await queryClient.invalidateQueries({ queryKey: queryKeys.me(), exact: true });
      }
      throw err;
    }
  };
}

function lastActive(session: SessionView, layout: Layout): string {
  if (session.current) {
    return layout === "desktop" ? "Active now" : "This device";
  }
  const at = session.last_seen_at;
  return isToday(at) ? `Today ${formatClock(at)}` : formatUnixDayMonth(at);
}

class ThisSessionKept extends Error {}

const THIS_SESSION_KEPT = "The other sessions are signed out, but this one is still signed in.";

function useSignOutEverywhere() {
  const queryClient = useQueryClient();
  const loggedOut = useLoggedOut();
  const everywhere = useMutation({
    mutationFn: async () => {
      await api.signOutMyOtherSessions();
      try {
        await api.logout();
      } catch (error) {
        throw new ThisSessionKept("this session's logout was refused", { cause: error });
      }
    },
    onSuccess: () => {
      toast.success("Signed out everywhere");
      loggedOut();
    },
    onError: (error) => {
      if (error instanceof ThisSessionKept) {
        // invalidateQueries never rejects; the list drops the sessions that did end.
        void queryClient.invalidateQueries({ queryKey: queryKeys.mySessions() });
      }
    },
  });
  const { error } = everywhere;
  return {
    running: everywhere.isPending,
    failure: everywhere.isError
      ? {
          error,
          fallback:
            error instanceof ThisSessionKept ? THIS_SESSION_KEPT : "Couldn't sign out everywhere.",
        }
      : null,
    signOut: () => everywhere.mutate(),
  };
}

function SessionsGroup() {
  const layout = useLayout();
  const sessions = useQuery({
    queryKey: queryKeys.mySessions(),
    queryFn: ({ signal }) => api.listMySessions(signal),
  });
  const everywhere = useSignOutEverywhere();
  const desktop = layout === "desktop";
  const label = everywhere.running ? "Signing out…" : "Sign out everywhere";

  const row = (session: SessionView) => {
    const device = describeDevice(session.user_agent);
    return (
      <SettingsRow
        key={session.handle}
        leading={<RowTile icon={DEVICE_ICON[device.kind]} />}
        title={device.name}
        {...(desktop && session.current ? { chip: THIS_DEVICE } : {})}
        detail={`${lastActive(session, layout)} · expires ${formatUnixDayMonth(session.expires_at)}`}
      />
    );
  };

  return (
    <SettingsGroup
      anchor="sessions"
      title="Sessions"
      drawn
      {...(sessions.data ? { count: sessions.data.length } : {})}
      {...(desktop
        ? {
            actions: (
              <Button
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                disabled={everywhere.running}
                onClick={everywhere.signOut}
              >
                {label}
              </Button>
            ),
          }
        : {})}
    >
      <QueryBand
        query={sessions}
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
        fallbackMessage="Couldn't load your sessions."
      >
        {(list) => (
          <div className={SETTINGS_CARD}>
            {list.map(row)}
            {desktop ? null : (
              <button
                type="button"
                disabled={everywhere.running}
                onClick={everywhere.signOut}
                className="flex min-h-14 w-full items-center px-4 py-2.5 text-left text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset disabled:opacity-50"
              >
                {label}
              </button>
            )}
          </div>
        )}
      </QueryBand>
      {everywhere.failure === null ? null : (
        <RowError error={everywhere.failure.error} fallback={everywhere.failure.fallback} />
      )}
    </SettingsGroup>
  );
}

function PhoneLogOut() {
  const { logOut, pending } = useLogout();
  return (
    <PhoneHeaderAction>
      <Button
        variant="ghost"
        className="h-11 px-2 text-body-m font-medium text-link hover:bg-transparent hover:text-link"
        disabled={pending}
        onClick={logOut}
      >
        Log out
      </Button>
    </PhoneHeaderAction>
  );
}

function ProfileCard({ username, role }: { username: string; role: string }) {
  return (
    <SettingsGroup anchor="profile" label="Profile">
      <div className={SETTINGS_CARD}>
        <div className="flex min-h-16 items-center gap-3 px-4 py-3">
          <UserAvatar username={username} className="size-10 text-body" />
          <span className="min-w-0">
            <span className="block truncate text-body-m font-medium lg:text-body">{username}</span>
            <span className="block text-small text-muted-foreground">{formatRole(role)}</span>
          </span>
        </div>
        <RowSection anchor="appearance" title="Appearance">
          <AppearanceCard inCard />
        </RowSection>
      </div>
    </SettingsGroup>
  );
}

function PasswordGroup({
  changePassword,
}: {
  changePassword: (body: ChangePasswordRequest) => Promise<void>;
}) {
  const layout = useLayout();
  const pane = useEditPane("password");
  const { isDirty } = useUnsavedChanges();
  const { toggle, discardDialog } = usePaneToggle(pane, {
    isDirty: isDirty("account.password"),
    // Closing unmounts the form, which drops its edits.
    onDiscard: () => {},
  });
  const handleChanged = usePasswordChanged(ADMIN_HOME);
  const paneId = useId();
  if (layout === "phone") {
    return (
      <SettingsGroup anchor="password" title="Password" drawn>
        <div className={SETTINGS_CARD}>
          <SettingsRow
            leading={<RowTile icon={Lock} />}
            title="Change password"
            detail="Signs you out everywhere"
            to={PASSWORD_PATH}
          />
        </div>
      </SettingsGroup>
    );
  }
  return (
    <SettingsGroup anchor="password" label="Password">
      <div className={SETTINGS_CARD}>
        <div>
          <SettingsRow
            leading={<RowTile icon={Lock} />}
            title="Password"
            detail="Changing it signs you out on every device."
            actions={
              <EditPaneButton
                pane={pane}
                toggle={toggle}
                title="Password"
                label="Change"
                controls={paneId}
              />
            }
          />
          {pane.open ? (
            <div id={paneId} className="px-4 pb-4 lg:pl-16">
              <ChangePasswordForm
                submit={changePassword}
                isAuthError={isAuthError}
                onChanged={handleChanged}
                onCancel={toggle}
              />
            </div>
          ) : null}
        </div>
      </div>
      {discardDialog}
    </SettingsGroup>
  );
}

/** Settings › Account: the profile with the theme, the signed-in sessions and the password. */
export function Account() {
  const user = useMe().data?.user;
  const changePassword = useChangePassword();
  if (user === undefined) {
    return null;
  }
  return (
    <>
      <PhoneLogOut />
      <div className="flex flex-col gap-6 lg:gap-8">
        <ProfileCard username={user.username} role={user.role} />
        <SessionsGroup />
        <PasswordGroup changePassword={changePassword} />
      </div>
    </>
  );
}

/** The phone's Change password page, pushed from Settings › Account; from `lg` the form is on Account. */
export function AccountPassword() {
  const layout = useLayout();
  const changePassword = useChangePassword();
  const handleChanged = usePasswordChanged(ADMIN_HOME);
  if (layout === "desktop") {
    return <Navigate to={settingsHref("account", "password")} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title="Change password" back={{ label: "Account", to: ACCOUNT_PATH }} />
      <div className={cn(SETTINGS_CARD, "p-4")}>
        <ChangePasswordForm
          submit={changePassword}
          isAuthError={isAuthError}
          onChanged={handleChanged}
        />
      </div>
    </div>
  );
}
