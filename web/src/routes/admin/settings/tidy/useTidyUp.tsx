import { useState, type ReactNode } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";

import { api } from "@/lib/api";
import { leftOutWords } from "@/lib/tidy";
import { invalidateLibrary } from "@/lib/ws";
import type { AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import type { StartScan } from "@/hooks/useLibraryScan";
import { LibrarySwitchRow } from "@/routes/admin/settings/library-switch-row";
import { TidyDialog } from "@/routes/admin/settings/tidy/tidy-dialog";
import { useLibrarySwitch, type LibrarySwitch } from "@/routes/admin/settings/useLibrarySwitch";

const TIDY_UP: LibrarySwitch = {
  id: "tidy-music-folders",
  field: "tidy_music_folders",
  label: "Tidy up music folders",
  description:
    "Each scan puts your songs into Artist/Album (Year) folders and names them like new downloads.",
  unread: "Couldn't load the setting for the music folders.",
};

/**
 * The switch that has each scan tidy up the music folders: its settings row, and the dialog that
 * shows what would change before it goes on. Going on from there starts a scan through `scan`.
 */
export function useTidyUp(scan: StartScan): { row: ReactNode; dialog: ReactNode } {
  const queryClient = useQueryClient();
  const { setting, state, turnOn } = useLibrarySwitch({
    scan,
    of: TIDY_UP,
    // Never rejects: a failed re-read shows in that query's own error state.
    onStoredOn: () => void invalidateLibrary(queryClient, "music"),
  });
  const [open, setOpen] = useState(false);
  const read = useMutation({
    mutationFn: (request: AbortController) => api.getLibraryLayout(request.signal),
  });

  const readPlan = () =>
    read.mutate(new AbortController(), {
      onSuccess: (plan) => {
        if (plan.albums === 0) {
          setOpen(false);
          state.onCheckedChange(true);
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
    if (on) {
      turnOn.reset();
      setOpen(true);
      readPlan();
    } else {
      state.onCheckedChange(false);
    }
  };

  // With no album to change there was no list to say which library folders are left out.
  const leftOut =
    read.data?.albums === 0
      ? read.data.left_out.folders
          .map(({ path, reason }) => `${path} ${leftOutWords(reason)}`)
          .join(", and ")
      : "";
  const settled = state.status === "idle" || state.status === "saved";
  const shown: AutosaveSwitchState = {
    ...state,
    ...(state.checked === true && settled && leftOut !== ""
      ? { status: "error", statusText: `On, but ${leftOut}.` }
      : {}),
    onCheckedChange: handleChange,
  };
  return {
    row: <LibrarySwitchRow of={TIDY_UP} setting={setting} state={shown} />,
    dialog: (
      <TidyDialog
        title={TIDY_UP.label}
        open={open}
        planRead={read}
        turnOn={turnOn}
        onClose={handleClose}
        onRetry={readPlan}
        onTurnOn={() => turnOn.mutate(undefined, { onSuccess: () => setOpen(false) })}
      />
    ),
  };
}
