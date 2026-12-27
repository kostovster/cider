import { useState, type ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, type LibrarySettingsView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { leftOutWords } from "@/lib/tidy";
import { invalidateLibrary } from "@/lib/ws";
import { useAutosaveSwitch, type AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import type { useStartScan } from "@/hooks/useLibraryScan";
import { SettingsSwitchRow, UnreadSwitchRow } from "@/components/blocks/settings-switch-row";
import { TidyDialog } from "@/routes/admin/settings/tidy/tidy-dialog";

const ID = "tidy-music-folders";
const LABEL = "Tidy up music folders";
const DESCRIPTION =
  "Each scan puts your songs into Artist/Album (Year) folders and names them like new downloads.";

/**
 * The switch that has each scan tidy up the music folders: its settings row, and the dialog that
 * shows what would change before it goes on. Going on from there starts a scan through `scan`.
 */
export function useTidyUp(scan: ReturnType<typeof useStartScan>): {
  row: ReactNode;
  dialog: ReactNode;
} {
  const queryClient = useQueryClient();
  const setting = useQuery(queries.librarySettings());
  const [open, setOpen] = useState(false);
  const read = useMutation({
    mutationFn: (request: AbortController) => api.getLibraryLayout(request.signal),
  });

  const store = async ({ updated_at: _updatedAt, ...fresh }: LibrarySettingsView, on: boolean) => {
    const stored = await api.updateLibrarySettings({ ...fresh, tidy_music_folders: on });
    if (on) {
      // Never rejects: a failed re-read shows in that query's own error state.
      void invalidateLibrary(queryClient, "music");
    }
    return stored;
  };
  const autosave = useAutosaveSwitch<LibrarySettingsView>({
    id: ID,
    label: LABEL,
    rowKey: queryKeys.librarySettings(),
    read: (settings) => settings.tidy_music_folders,
    persist: { kind: "whole-row", fetchFresh: () => api.getLibrarySettings(), write: store },
  });
  const turnOn = useMutation({
    // The scope of the switch's own writes, so the two never write the row at once.
    scope: { id: queryKeys.librarySettings().join(":") },
    mutationFn: async () => store(await api.getLibrarySettings(), true),
    onSuccess: (stored) => {
      queryClient.setQueryData(queryKeys.librarySettings(), stored);
      setOpen(false);
      scan.start.mutate();
    },
  });

  const readPlan = () =>
    read.mutate(new AbortController(), {
      onSuccess: (plan) => {
        if (plan.albums === 0) {
          setOpen(false);
          autosave.onCheckedChange(true);
        }
      },
    });
  const handleClose = () => {
    if (read.isPending) {
      const request = read.variables;
      // Forgotten first, so what comes of it is nobody's answer.
      read.reset();
      request.abort();
    }
    setOpen(false);
  };
  const handleChange = (on: boolean) => {
    turnOn.reset();
    if (on) {
      setOpen(true);
      readPlan();
    } else {
      autosave.onCheckedChange(false);
    }
  };

  // With no album to change there was no list to say which library folders are left out.
  const leftOut =
    read.data?.albums === 0
      ? read.data.left_out.folders
          .map(({ path, reason }) => `${path} ${leftOutWords(reason)}`)
          .join(", and ")
      : "";
  const settled = autosave.status === "idle" || autosave.status === "saved";
  const saved = (): Pick<AutosaveSwitchState, "status" | "statusText"> => {
    if (turnOn.isSuccess) {
      return scan.failed
        ? { status: "error", statusText: "On, but the scan did not start." }
        : { status: "idle", statusText: "" };
    }
    return autosave.checked === true && settled && leftOut !== ""
      ? { status: "error", statusText: `On, but ${leftOut}.` }
      : autosave;
  };
  const { status, statusText } = saved();
  const state: AutosaveSwitchState = {
    ...autosave,
    status,
    statusText,
    onCheckedChange: handleChange,
  };
  const row = (
    <div className="px-4 py-2.5 lg:py-3">
      {setting.isLoadingError ? (
        <UnreadSwitchRow
          label={LABEL}
          message="Couldn't load the setting for the music folders."
          // refetch never rejects; a failure renders this row again.
          onRetry={() => void setting.refetch()}
        />
      ) : (
        <SettingsSwitchRow id={ID} label={LABEL} description={DESCRIPTION} state={state} />
      )}
    </div>
  );
  return {
    row,
    dialog: (
      <TidyDialog
        title={LABEL}
        open={open}
        planRead={read}
        turnOn={turnOn}
        onClose={handleClose}
        onRetry={readPlan}
      />
    ),
  };
}
