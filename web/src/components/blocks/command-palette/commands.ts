import { Film, House, Inbox, Music, Settings, Tv, User } from "lucide-react";

import { SETTINGS_ROOT, settingsSection } from "@/routes/admin/settings/sections";

interface NavCommand {
  id: string;
  label: string;
  icon: typeof Film;
  to: string;
}

export const NAV_COMMANDS: ReadonlyArray<NavCommand> = [
  { id: "go-home", label: "Home", icon: House, to: "/admin" },
  { id: "go-movies", label: "Movies", icon: Film, to: "/admin/movies" },
  { id: "go-series", label: "Series", icon: Tv, to: "/admin/series" },
  { id: "go-music", label: "Music", icon: Music, to: "/admin/artists" },
  { id: "go-requests", label: "Requests", icon: Inbox, to: "/admin/requests" },
  { id: "go-settings", label: "Settings", icon: Settings, to: SETTINGS_ROOT },
  { id: "go-account", label: "Account", icon: User, to: settingsSection("account").path },
];
