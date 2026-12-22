import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useNavigate } from "react-router";
import { Disc3, Film, Plus, Settings, SunMoon, type LucideIcon } from "lucide-react";

import { libraryPath, musicGroups, type MusicGroup } from "@/lib/addTitle";
import { isLibraryOff } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLayout } from "@/hooks/useLayout";
import { useUiStore } from "@/store";
import type { AddPick, AddTitleKind } from "@/store/add-title";
import { namedCommands, PAGES } from "@/components/blocks/command-palette/commands";
import { leadingGroup } from "@/components/blocks/command-palette/lead";
import { LibraryGroup } from "@/components/blocks/command-palette/library-group";
import { useLibrarySearch } from "@/components/blocks/command-palette/library-search";
import { GROUP, Heading, ITEM, KBD } from "@/components/blocks/command-palette/parts";
import { ProviderGroup } from "@/components/blocks/command-palette/provider-group";
import {
  useMusicbrainzSearch,
  useTmdbSearch,
} from "@/components/blocks/command-palette/provider-search";
import { pickValue, wholeValue } from "@/components/blocks/command-palette/rows";
import { useSelection } from "@/components/blocks/command-palette/selection";
import {
  Command as CommandMenu,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { settingsHref } from "@/routes/admin/settings/sections";
import { searchSettings, settingsPageLabel } from "@/routes/admin/settings/settings-registry";

const DEBOUNCE_MS = 120;
const SETTINGS_HITS = 6;

type Provider = "tmdb" | "musicbrainz";

interface ProviderSearch {
  readonly provider: Provider;
  readonly value: string;
  readonly icon: LucideIcon;
  readonly label: string;
  readonly scope: string;
}

const PROVIDER_SEARCHES: readonly ProviderSearch[] = [
  {
    provider: "tmdb",
    value: "search-tmdb",
    icon: Film,
    label: "Search TMDB for",
    scope: "Movies and series",
  },
  {
    provider: "musicbrainz",
    value: "search-musicbrainz",
    icon: Disc3,
    label: "Search MusicBrainz for",
    scope: "Artists and albums",
  },
];

interface Under<T> {
  readonly words: string;
  readonly values: readonly T[];
}

const NONE = { words: "", values: [] } as const;

function under<T>(given: Under<T>, words: string): readonly T[] {
  return given.words === words ? given.values : [];
}

function PaletteFooter({ enterHint }: { enterHint: string }) {
  return (
    <div className="flex h-10 shrink-0 items-center gap-4 border-t border-border px-4 text-caption text-muted-foreground">
      <span className="flex items-center gap-1">
        <kbd className={KBD}>↑</kbd>
        <kbd className={KBD}>↓</kbd>
        move
      </span>
      <span className="flex items-center gap-1">
        <kbd className={KBD}>↵</kbd>
        {enterHint}
      </span>
    </div>
  );
}

interface CommandPaletteBodyProps {
  onClose: () => void;
}

export function CommandPaletteBody({ onClose }: CommandPaletteBodyProps) {
  const navigate = useNavigate();
  const phone = useLayout() === "phone";
  const openAddModal = useUiStore((s) => s.openAddModal);
  const openAddPick = useUiStore((s) => s.openAddPick);
  const setTheme = useUiStore((s) => s.setTheme);
  const theme = useUiStore((s) => s.theme);

  const [typed, setTyped] = useState("");
  const words = useDebouncedValue(typed.trim(), DEBOUNCE_MS);
  // Each holds for the words it was given under; other words start over.
  const [asked, setAsked] = useState<Under<Provider>>(NONE);
  const [opened, setOpened] = useState<Under<MusicGroup["kind"]>>(NONE);
  const [entered, setEntered] = useState(false);
  const providers = under(asked, words);
  const wholeGroups = under(opened, words);

  const go = (to: string) => {
    onClose();
    navigate(to);
  };
  const add = (kind: AddTitleKind) => () => {
    onClose();
    openAddModal(kind);
  };
  const handlePick = (pick: AddPick) => {
    const held = libraryPath(pick);
    if (held !== null) {
      go(held);
      return;
    }
    onClose();
    openAddPick(pick);
  };

  const library = useLibrarySearch(words);
  const hits = library.hits.map((hit) => ({ ...hit, run: () => go(hit.href) }));
  const tmdb = useTmdbSearch(words, providers.includes("tmdb"));
  const musicbrainz = useMusicbrainzSearch(words, providers.includes("musicbrainz"));
  const musicOff = isLibraryOff(musicbrainz.artist.error);
  const music = musicGroups(words, {
    artists: musicbrainz.artist.picks,
    albums: musicbrainz.album.picks,
  }).map((group) => ({
    ...group,
    shown: wholeGroups.includes(group.kind) ? group.picks.length : group.shown,
  }));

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
  const settings = searchSettings(words, SETTINGS_HITS).map((entry) => ({
    value: `setting:${entry.id}`,
    label: entry.label,
    icon: Settings,
    page: settingsPageLabel(entry),
    run: () => go(settingsHref(entry.page, entry.anchor)),
  }));
  const searches = PROVIDER_SEARCHES.filter(
    ({ provider }) => words !== "" && !providers.includes(provider),
  ).map((search) => ({
    ...search,
    run: () => setAsked({ words, values: [...providers, search.provider] }),
  }));

  const shown: Readonly<Record<Provider, readonly AddPick[]>> = {
    tmdb: tmdb.picks,
    musicbrainz: music.flatMap((group) => group.picks.slice(0, group.shown)),
  };
  const [hit] = hits;
  const [action] = actions;
  const [setting] = settings;
  const [search] = searches;
  const leading = leadingGroup(words, { library: hit, actions: action, settings: setting });
  const leader = { library: hit, actions: action, settings: setting, provider: search }[leading];
  const answered = providers.at(-1);
  const firstPick = answered === undefined ? undefined : shown[answered][0];

  const settled = typed.trim() === words && !library.loading;
  const asking = [tmdb, musicbrainz.artist, musicbrainz.album].some(({ loading }) => loading);
  const selectable = settled && !asking;
  const { selected, select, menu, hand } = useSelection({
    at: [words, ...providers, selectable].join("/"),
    lead: selectable ? (firstPick ? pickValue(firstPick) : (leader?.value ?? null)) : null,
    values: [
      ...[...hits, ...searches, ...settings, ...actions].map(({ value }) => value),
      ...[...shown.tmdb, ...shown.musicbrainz].map(pickValue),
      ...music.map(({ kind }) => wholeValue(kind)),
    ],
  });

  // Enter pressed ahead of the library's answer runs the first row once that is in.
  useEffect(() => {
    if (!entered || !settled) {
      return;
    }
    setEntered(false);
    if (!library.failed) {
      leader?.run();
    }
  }, [entered, settled, library.failed, leader]);

  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) {
      return;
    }
    const control =
      event.target instanceof Element ? event.target.closest<HTMLElement>("a, button") : null;
    if (event.repeat) {
      event.preventDefault();
    } else if (control !== null) {
      // cmdk would take the key for its selected row.
      event.preventDefault();
      control.click();
    } else if (!settled) {
      event.preventDefault();
      setEntered(true);
    }
  };

  const adds = [...shown.tmdb, ...shown.musicbrainz].filter((pick) => libraryPath(pick) === null);
  const enterHint = searches.some(({ value }) => value === selected)
    ? "search"
    : adds.some((pick) => pickValue(pick) === selected)
      ? "add"
      : "open";

  const field = {
    autoFocus: true,
    value: typed,
    onValueChange: (value: string) => {
      setTyped(value);
      setEntered(false);
    },
    placeholder: "Search library, or jump to…",
  };
  const actionsGroup =
    actions.length > 0 ? (
      <CommandGroup
        key="actions"
        className={GROUP}
        heading={<Heading label={words === "" ? "Go to" : "Actions"} />}
      >
        {actions.map(({ value, label, icon: Icon, run }) => (
          <CommandItem key={value} value={value} onSelect={run} className={ITEM}>
            <Icon />
            <span>{label}</span>
          </CommandItem>
        ))}
      </CommandGroup>
    ) : null;
  const settingsGroup =
    settings.length > 0 ? (
      <CommandGroup key="settings" className={GROUP} heading={<Heading label="Settings" />}>
        {settings.map(({ value, label, icon: Icon, page, run }) => (
          <CommandItem key={value} value={value} onSelect={run} className={ITEM}>
            <Icon />
            <span className="truncate">{label}</span>
            <span className="ml-auto shrink-0 text-small text-muted-foreground">{page}</span>
          </CommandItem>
        ))}
      </CommandGroup>
    ) : null;

  return (
    <div className="contents" {...hand}>
      <CommandMenu
        shouldFilter={false}
        loop
        label="Command palette"
        {...menu}
        onKeyDown={handleKeyDown}
        className={cn("rounded-none border-none", phone ? "bg-background" : "bg-card")}
      >
        {phone ? (
          <div className="flex shrink-0 items-center gap-2 px-4 pt-3 pb-2">
            <div className="min-w-0 flex-1 [&_[data-slot=command-input-wrapper]]:h-11 [&_[data-slot=command-input-wrapper]]:rounded-lg [&_[data-slot=command-input-wrapper]]:border [&_[data-slot=command-input-wrapper]]:border-input [&_[data-slot=command-input-wrapper]]:px-3 [&_[data-slot=command-input-wrapper]]:py-0 [&_[data-slot=command-input-wrapper]>kbd]:hidden [&_[data-slot=command-input-wrapper]>svg]:text-foreground [&_[data-slot=command-input]]:text-body-m">
              <CommandInput {...field} />
            </div>
            <button
              type="button"
              onClick={onClose}
              className="h-11 rounded-md px-1 text-body-m text-link outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              Cancel
            </button>
          </div>
        ) : (
          <CommandInput {...field} className="text-body-m" />
        )}
        <CommandList className={cn(phone ? "max-h-none flex-1 px-2" : "max-h-[60vh]")}>
          {leading === "actions" ? actionsGroup : null}
          {leading === "settings" ? settingsGroup : null}
          <LibraryGroup
            hits={hits}
            loading={library.loading}
            failed={library.failed}
            onRetry={library.retry}
          />
          {providers.includes("tmdb") ? (
            <ProviderGroup
              provider="TMDB"
              titles="movies and series"
              media="movies"
              answer={tmdb}
              nothing={`Nothing matched “${words}”.`}
              onPick={handlePick}
              onLeave={onClose}
            />
          ) : null}
          {providers.includes("musicbrainz") && musicOff ? (
            <ProviderGroup
              provider="MusicBrainz"
              titles="artists and albums"
              media="music"
              answer={musicbrainz.artist}
              nothing=""
              onPick={handlePick}
              onLeave={onClose}
            />
          ) : null}
          {providers.includes("musicbrainz") && !musicOff
            ? music.map(({ kind, picks, shown: count }) => (
                <ProviderGroup
                  key={kind}
                  provider="MusicBrainz"
                  titles={`${kind}s`}
                  media="music"
                  answer={{ ...musicbrainz[kind], picks }}
                  nothing={`No ${kind} matched “${words}”.`}
                  fold={{
                    shown: count,
                    value: wholeValue(kind),
                    label: `Show all ${formatCount(picks.length)} ${kind}s`,
                    onOpen: () => {
                      const next = picks[count];
                      setOpened({ words, values: [...wholeGroups, kind] });
                      if (next !== undefined) {
                        select(pickValue(next));
                      }
                    },
                  }}
                  onPick={handlePick}
                  onLeave={onClose}
                />
              ))
            : null}
          {searches.length > 0 ? (
            <CommandGroup className={GROUP}>
              {searches.map(({ value, icon: Icon, label, scope, run }) => (
                <CommandItem key={value} value={value} onSelect={run} className={ITEM}>
                  <Icon className="size-4.5" aria-hidden />
                  <span className="min-w-0 flex-1">
                    {label} “{words}”
                  </span>
                  <span className="shrink-0 text-small text-muted-foreground">{scope}</span>
                  {selected === value ? (
                    <kbd className={cn(KBD, "shrink-0 text-muted-foreground")}>↵</kbd>
                  ) : null}
                </CommandItem>
              ))}
            </CommandGroup>
          ) : null}
          {leading === "settings" ? null : settingsGroup}
          {leading === "actions" ? null : actionsGroup}
        </CommandList>
        {phone ? null : <PaletteFooter enterHint={enterHint} />}
      </CommandMenu>
    </div>
  );
}

/**
 * The dialog shell. Open state is the store's `commandPaletteOpen` slice. The heavy `cmdk` body
 * mounts only while open (and this whole module is lazy-loaded by its host), so
 * the palette's deps stay out of the initial chunk.
 */
export function CommandPalette() {
  const open = useUiStore((s) => s.commandPaletteOpen);
  const setOpen = useUiStore((s) => s.setCommandPaletteOpen);
  const layout = useLayout();
  const triggerRef = useRef<HTMLElement | null>(null);

  // Restore focus to the element that had it before the palette opened (the
  // ⌘K trigger in the common case) — cmdk traps focus while open; this returns
  // it on close per the a11y contract.
  useEffect(() => {
    if (open) {
      const focused = document.activeElement;
      triggerRef.current = focused instanceof HTMLElement ? focused : null;
    } else {
      triggerRef.current?.focus();
    }
  }, [open]);

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent
        showCloseButton={false}
        className={cn(
          "gap-0 overflow-hidden p-0",
          layout === "desktop"
            ? "top-24 left-content-center max-w-160 translate-y-0 sm:max-w-160"
            : "top-0 left-0 flex h-dvh max-h-none max-w-none translate-x-0 translate-y-0 flex-col rounded-none border-0 bg-background pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) sm:max-w-none [&_[data-slot=command]]:min-h-0 [&_[data-slot=command]]:flex-1",
        )}
      >
        <DialogHeader chrome={false} className="sr-only">
          <DialogTitle>Command palette</DialogTitle>
          <DialogDescription>
            Search your library, add a title, or jump to a page.
          </DialogDescription>
        </DialogHeader>
        {open ? <CommandPaletteBody onClose={() => setOpen(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}
