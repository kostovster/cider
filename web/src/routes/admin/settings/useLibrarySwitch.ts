import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, type LibrarySettingsView, type ScanStatusView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { useAutosaveSwitch, type AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import { ranSince, useScanStatus, type StartScan } from "@/hooks/useLibraryScan";

const ROW_KEY = queryKeys.librarySettings();

/** One of the library settings' switches, and what its row says. */
export interface LibrarySwitch {
  id: string;
  field: "tidy_music_folders" | "tag_music_files";
  label: string;
  description: string;
  /** Said in its place when the setting could not be read. */
  unread: string;
}

/**
 * One switch of the library settings. `state` autosaves it; `turnOn` stores it as on, then
 * starts a scan through `scan`, and `state` says so when that scan did not start. `onStoredOn`
 * runs whenever it was stored as on, either way.
 */
export function useLibrarySwitch({
  scan,
  of: { id, field, label },
  onStoredOn,
}: {
  scan: StartScan;
  of: LibrarySwitch;
  onStoredOn?: () => void;
}) {
  const queryClient = useQueryClient();
  const setting = useQuery(queries.librarySettings());
  const now = useScanStatus().data;

  const store = async ({ updated_at: _updatedAt, ...fresh }: LibrarySettingsView, on: boolean) => {
    const stored = await api.updateLibrarySettings({ ...fresh, [field]: on });
    if (on) {
      onStoredOn?.();
    }
    return stored;
  };
  const autosave = useAutosaveSwitch<LibrarySettingsView>({
    id,
    label,
    rowKey: ROW_KEY,
    read: (settings) => settings[field],
    persist: { kind: "whole-row", fetchFresh: () => api.getLibrarySettings(), write: store },
  });
  const turnOn = useMutation({
    // The scope of every autosaved write of the row, so no two write it at once.
    scope: { id: ROW_KEY.join(":") },
    mutationFn: async () => store(await api.getLibrarySettings(), true),
    onMutate: () => queryClient.getQueryData<ScanStatusView>(queryKeys.scanStatus()),
    onSuccess: async (stored) => {
      // A read on its way since before this write would show the switch off again.
      await queryClient.cancelQueries({ queryKey: ROW_KEY });
      queryClient.setQueryData(ROW_KEY, stored);
      scan.start.mutate();
    },
  });

  const scanMissing = scan.failed && !ranSince(now, turnOn.context);
  const state: AutosaveSwitchState = {
    ...autosave,
    ...(turnOn.isSuccess
      ? {
          status: scanMissing ? "error" : "idle",
          statusText: scanMissing ? "On, but the scan did not start." : "",
        }
      : {}),
    onCheckedChange: (on) => {
      turnOn.reset();
      autosave.onCheckedChange(on);
    },
  };
  return { setting, state, turnOn };
}
