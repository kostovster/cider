import { AppearanceCard } from "@/components/blocks/appearance-card";
import { ChangePasswordForm } from "@/components/blocks/change-password-form";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { usePasswordChanged } from "@/hooks/usePasswordChanged";
import type { ChangePasswordRequest } from "@/lib/api";
import { formatRole } from "@/lib/format";
import { cn } from "@/lib/utils";

export interface AccountPanelProps {
  username: string;
  /** The served role; any role but `admin` reads as Household. */
  role: string;
  changePassword: (body: ChangePasswordRequest) => Promise<void>;
  isAuthError: (err: unknown) => boolean;
  loginPath: string;
}

function ProfileRows({ username, role }: { username: string; role: string }) {
  const rows = [
    ["Username", username],
    ["Role", formatRole(role)],
  ] as const;
  return (
    <dl className={SETTINGS_CARD}>
      {rows.map(([label, value]) => (
        <div
          key={label}
          className="flex min-h-14 items-center justify-between gap-4 px-4 py-2.5 text-body-m lg:grid lg:grid-cols-[200px_minmax(0,1fr)] lg:py-3 lg:text-body"
        >
          <dt className="lg:text-muted-foreground">{label}</dt>
          <dd className="min-w-0 truncate text-muted-foreground lg:text-foreground" title={value}>
            {value}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/**
 * The request portal's Account page body: the profile, the theme for this browser
 * and the password, under the `account` anchors.
 */
export function AccountPanel({
  username,
  role,
  changePassword,
  isAuthError,
  loginPath,
}: AccountPanelProps) {
  const handleChanged = usePasswordChanged(loginPath);

  return (
    <div className="flex flex-col gap-6 lg:gap-8">
      <SettingsGroup anchor="profile" label="Profile">
        <ProfileRows username={username} role={role} />
      </SettingsGroup>
      <SettingsGroup anchor="appearance" title="Appearance" drawn>
        <AppearanceCard />
      </SettingsGroup>
      <SettingsGroup anchor="password" title="Password" drawn>
        <div className={cn(SETTINGS_CARD, "p-4")}>
          <ChangePasswordForm
            submit={changePassword}
            isAuthError={isAuthError}
            onChanged={handleChanged}
          />
        </div>
      </SettingsGroup>
    </div>
  );
}
