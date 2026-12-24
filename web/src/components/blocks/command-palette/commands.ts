import {
  Download,
  Film,
  FolderSearch,
  House,
  Inbox,
  Music,
  Settings,
  Tv,
  User,
  type LucideIcon,
} from "lucide-react";

import { byMatch, nameQuery } from "@/lib/names";
import { ADMIN_HOME, DOWNLOADS_PATH, REQUESTS_PATH, SCAN_REVIEW_PATH } from "@/lib/pages";
import { SETTINGS_ROOT, settingsSection } from "@/lib/settingsSections";
import { listPath } from "@/lib/titlePath";

/** A page or an action the palette runs by its name. */
export interface Command {
  readonly value: string;
  readonly label: string;
  readonly icon: LucideIcon;
  readonly run: () => void;
}

export const PAGES: ReadonlyArray<Omit<Command, "run"> & { readonly to: string }> = [
  { value: "go-home", label: "Home", icon: House, to: ADMIN_HOME },
  { value: "go-movies", label: "Movies", icon: Film, to: listPath("movie") },
  { value: "go-series", label: "Series", icon: Tv, to: listPath("series") },
  { value: "go-music", label: "Music", icon: Music, to: listPath("artist") },
  { value: "go-requests", label: "Requests", icon: Inbox, to: REQUESTS_PATH },
  { value: "go-downloads", label: "Downloads", icon: Download, to: DOWNLOADS_PATH },
  { value: "go-scan-review", label: "Scan review", icon: FolderSearch, to: SCAN_REVIEW_PATH },
  { value: "go-settings", label: "Settings", icon: Settings, to: SETTINGS_ROOT },
  { value: "go-account", label: "Account", icon: User, to: settingsSection("account").path },
];

/** The commands named by what was typed, best first; all of them when nothing was. */
export function namedCommands(typed: string, commands: readonly Command[]): readonly Command[] {
  const query = nameQuery(typed);
  if (query === null) {
    return commands;
  }
  const nameOf = ({ label }: Command) => ({ title: label });
  return byMatch(
    commands.filter((command) => query.match(nameOf(command)) !== null),
    { query, nameOf },
  );
}
