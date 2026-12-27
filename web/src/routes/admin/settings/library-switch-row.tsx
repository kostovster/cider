import type { UseQueryResult } from "@tanstack/react-query";

import type { LibrarySettingsView } from "@/lib/api";
import type { AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import { SettingsSwitchRow, UnreadSwitchRow } from "@/components/blocks/settings-switch-row";
import type { LibrarySwitch } from "@/routes/admin/settings/useLibrarySwitch";

/** The row of a library switch in the scan's card, or why its setting could not be read. */
export function LibrarySwitchRow({
  of: { id, label, description, unread },
  setting,
  state,
}: {
  of: LibrarySwitch;
  setting: UseQueryResult<LibrarySettingsView>;
  state: AutosaveSwitchState;
}) {
  return (
    <div className="px-4 py-2.5 lg:py-3">
      {setting.isLoadingError ? (
        <UnreadSwitchRow
          label={label}
          message={unread}
          // refetch never rejects; a failure renders this row again.
          onRetry={() => void setting.refetch()}
        />
      ) : (
        <SettingsSwitchRow id={id} label={label} description={description} state={state} />
      )}
    </div>
  );
}
