import type { ReactNode } from "react";

import type { StartScan } from "@/hooks/useLibraryScan";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { LibrarySwitchRow } from "@/routes/admin/settings/library-switch-row";
import { useLibrarySwitch, type LibrarySwitch } from "@/routes/admin/settings/useLibrarySwitch";

const SONG_NAMES: LibrarySwitch = {
  id: "names-in-songs",
  field: "tag_music_files",
  label: "Write names into songs",
  description:
    "Scans and new downloads write the album, artist, numbers, year and MusicBrainz ids into your songs. The sound stays the same.",
  unread: "Couldn't load the setting for the names in songs.",
};

/**
 * The switch that has cider write its own names into the songs: its settings row, and the
 * question asked before it goes on. Going on from there starts a scan through `scan`.
 */
export function useSongNames(scan: StartScan): { row: ReactNode; dialog: ReactNode } {
  const { setting, state, turnOn } = useLibrarySwitch({ scan, of: SONG_NAMES });
  const { confirm, dialog } = useConfirmDialog();

  const ask = async () => {
    try {
      await confirm({
        title: "Write names into your songs?",
        description:
          "What a song says about itself today is replaced by what cider knows, and cider can't undo it. The first scan reads every song and can take an hour or more. Songs that share their file with a download become files of their own and take that space again.",
        confirmLabel: "Turn on and scan",
        tone: "primary",
        drawn: true,
        action: async () => {
          await turnOn.mutateAsync();
        },
      });
    } catch (error) {
      if (!(error instanceof ConfirmCancelledError)) {
        throw error;
      }
    }
  };
  const handleChange = (on: boolean) => {
    if (on) {
      // Never rejects: a refusal stands in the dialog, a cancel is caught.
      void ask();
    } else {
      state.onCheckedChange(false);
    }
  };

  return {
    row: (
      <LibrarySwitchRow
        of={SONG_NAMES}
        setting={setting}
        state={{ ...state, onCheckedChange: handleChange }}
      />
    ),
    dialog,
  };
}
