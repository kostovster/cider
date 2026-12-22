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
import { SETTINGS_ROOT, settingsSection } from "@/routes/admin/settings/sections";

/** A page or an action the palette runs by its name. */
export interface Command {
  readonly value: string;
  readonly label: string;
  readonly icon: LucideIcon;
  readonly run: () => void;
}

export const PAGES: ReadonlyArray<Omit<Command, "run"> & { readonly to: string }> = [
  { value: "go-home", label: "Home", icon: House, to: "/admin" },
  { value: "go-movies", label: "Movies", icon: Film, to: "/admin/movies" },
  { value: "go-series", label: "Series", icon: Tv, to: "/admin/series" },
  { value: "go-music", label: "Music", icon: Music, to: "/admin/artists" },
  { value: "go-requests", label: "Requests", icon: Inbox, to: "/admin/requests" },
  { value: "go-downloads", label: "Downloads", icon: Download, to: "/admin/downloads" },
  {
    value: "go-scan-review",
    label: "Scan review",
    icon: FolderSearch,
    to: "/admin/library/review",
  },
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
    query,
    nameOf,
  );
}
