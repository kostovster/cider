import { useNavigate } from "react-router";
import { Plus, Settings, SunMoon } from "lucide-react";

import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";
import { namedCommands, PAGES, type Command } from "@/components/blocks/command-palette/commands";
import { settingsHref } from "@/routes/admin/settings/sections";
import { searchSettings, settingsPageLabel } from "@/routes/admin/settings/settings-registry";

const SETTINGS_HITS = 6;

/** A setting the palette opens, and the page it stands on. */
export interface SettingCommand extends Command {
  readonly page: string;
}

/** The pages, actions and settings `words` name; each closes the palette, but the theme's. */
export function usePaletteCommands({ words, onClose }: { words: string; onClose: () => void }) {
  const navigate = useNavigate();
  const openAddModal = useUiStore((s) => s.openAddModal);
  const setTheme = useUiStore((s) => s.setTheme);
  const theme = useUiStore((s) => s.theme);

  const go = (to: string) => {
    onClose();
    navigate(to);
  };
  const add = (kind: AddTitleKind) => () => {
    onClose();
    openAddModal(kind);
  };
  const actions = namedCommands(words, [
    ...PAGES.map(({ to, ...page }) => ({ ...page, run: () => go(to) })),
    { value: "action-add-movie", label: "Add movie…", icon: Plus, run: add("movie") },
    { value: "action-add-series", label: "Add series…", icon: Plus, run: add("series") },
    { value: "action-add-music", label: "Add artist or album…", icon: Plus, run: add("artist") },
    {
      value: "action-toggle-theme",
      label: "Toggle theme",
      icon: SunMoon,
      run: () => setTheme(theme === "dark" ? "light" : "dark"),
    },
  ]);
  const settings = searchSettings(words, SETTINGS_HITS).map((entry): SettingCommand => ({
    value: `setting:${entry.id}`,
    label: entry.label,
    icon: Settings,
    page: settingsPageLabel(entry),
    run: () => go(settingsHref(entry.page, entry.anchor)),
  }));
  return { go, actions, settings };
}
