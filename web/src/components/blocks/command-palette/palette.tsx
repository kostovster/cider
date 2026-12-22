import { useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router";
import { Disc3, Film, Plus, Search as SearchIcon, Settings, SunMoon } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { cn } from "@/lib/utils";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLayout } from "@/hooks/useLayout";
import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";
import {
  Command,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ErrorState } from "@/components/primitives/error-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { ReleasePicker } from "@/components/blocks/release-picker";
import { NAV_COMMANDS } from "@/components/blocks/command-palette/commands";
import { useLibrarySearch } from "@/components/blocks/command-palette/library-search";
import {
  GROUP,
  GroupSkeleton,
  Heading,
  ITEM,
  KBD,
  Thumb,
} from "@/components/blocks/command-palette/parts";
import {
  useMusicbrainzSearch,
  useTmdbSearch,
  type AddHit,
} from "@/components/blocks/command-palette/provider-search";
import { settingsHref } from "@/routes/admin/settings/sections";
import {
  searchSettings,
  settingsPageLabel,
  type SettingsEntry,
} from "@/routes/admin/settings/settings-registry";

const DEBOUNCE_MS = 220;
const SETTINGS_HITS = 6;

const TMDB_ROW = "search-tmdb";
const MUSICBRAINZ_ROW = "search-musicbrainz";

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
  const layout = useLayout();
  const openAddModal = useUiStore((s) => s.openAddModal);
  const openAddPick = useUiStore((s) => s.openAddPick);
  const setTheme = useUiStore((s) => s.setTheme);
  const theme = useUiStore((s) => s.theme);

  const [query, setQuery] = useState("");
  const debounced = useDebouncedValue(query.trim(), DEBOUNCE_MS);
  const active = debounced.length > 0;
  // The query each provider was asked about; a new query asks again.
  const [asked, setAsked] = useState<{ tmdb: string | null; musicbrainz: string | null }>({
    tmdb: null,
    musicbrainz: null,
  });
  const tmdbAsked = active && asked.tmdb === debounced;
  const musicbrainzAsked = active && asked.musicbrainz === debounced;
  const [selected, setSelected] = useState("");

  const settingsHits = searchSettings(query, SETTINGS_HITS);
  const [releaseQuery, setReleaseQuery] = useState<string | null>(null);

  const {
    libraryHits,
    libraryLoading,
    libraryError,
    musicDisabled,
    retry: retryLibrary,
  } = useLibrarySearch(debounced, active);
  const tmdb = useTmdbSearch(debounced, tmdbAsked);
  const musicbrainz = useMusicbrainzSearch(debounced, musicbrainzAsked);
  const tmdbHits = tmdb.hits;
  const musicbrainzHits = musicbrainz.hits;
  const needle = debounced.toLowerCase();
  const navMatches = active
    ? NAV_COMMANDS.filter((c) => c.label.toLowerCase().includes(needle))
    : NAV_COMMANDS;
  const actions = [
    { id: "action-add-movie", label: "Add movie…", icon: Plus, run: () => openAdd("movie") },
    { id: "action-add-series", label: "Add series…", icon: Plus, run: () => openAdd("series") },
    {
      id: "action-search-releases",
      label: "Search releases…",
      icon: SearchIcon,
      run: () => setReleaseQuery(query.trim()),
    },
    {
      id: "action-toggle-theme",
      label: "Toggle theme",
      icon: SunMoon,
      run: () => setTheme(theme === "dark" ? "light" : "dark"),
    },
  ].filter((action) => !active || action.label.toLowerCase().includes(needle));

  // A new query selects "Search TMDB for …", as the drawn palette does; an
  // answer from TMDB or MusicBrainz selects its first title.
  useEffect(() => {
    if (active) {
      setSelected(TMDB_ROW);
    }
  }, [active, debounced]);
  const firstTmdb = tmdbHits[0]?.key;
  const firstMusicbrainz = musicbrainzHits[0]?.key;
  useEffect(() => {
    if (firstTmdb !== undefined) {
      setSelected(firstTmdb);
    }
  }, [firstTmdb]);
  useEffect(() => {
    if (firstMusicbrainz !== undefined) {
      setSelected(firstMusicbrainz);
    }
  }, [firstMusicbrainz]);

  function openAdd(kind: AddTitleKind) {
    onClose();
    openAddModal(kind, query.trim());
  }

  const go = (to: string) => {
    onClose();
    navigate(to);
  };

  const pickAdd = (hit: AddHit) => {
    if (hit.heldAt !== null) {
      go(hit.heldAt);
      return;
    }
    onClose();
    openAddPick(hit.pick);
  };

  const phone = layout === "phone";
  const isAddRow = (value: string) => value.startsWith("add-");
  const enterHint =
    selected === TMDB_ROW || selected === MUSICBRAINZ_ROW
      ? "search"
      : isAddRow(selected)
        ? "add"
        : "open";

  const addRow = (hit: AddHit) => (
    <CommandItem key={hit.key} value={hit.key} onSelect={() => pickAdd(hit)} className={ITEM}>
      <Thumb url={hit.imageUrl} kind={hit.kind} phone={phone} />
      <span className="min-w-0 flex-1">
        <span className="block truncate font-medium">{hit.title}</span>
        <span className="block truncate text-small text-muted-foreground">{hit.caption}</span>
      </span>
      {hit.heldAt !== null ? (
        <span className="shrink-0 text-small text-muted-foreground">In library</span>
      ) : (
        <span className="shrink-0 text-small text-link">Add</span>
      )}
    </CommandItem>
  );

  const providerRow = (value: string, Icon: typeof Film, label: string, scope: string) => (
    <CommandItem
      value={value}
      onSelect={() =>
        setAsked((current) =>
          value === TMDB_ROW
            ? { ...current, tmdb: debounced }
            : { ...current, musicbrainz: debounced },
        )
      }
      className={ITEM}
    >
      <Icon className="size-4.5" aria-hidden />
      <span className="min-w-0 flex-1">
        {label} “{debounced}”
      </span>
      <span className="shrink-0 text-small text-muted-foreground">{scope}</span>
      {selected === value ? (
        <kbd className={cn(KBD, "shrink-0 text-muted-foreground")}>↵</kbd>
      ) : null}
    </CommandItem>
  );

  const providerGroup = (
    label: string,
    {
      hits,
      loading,
      error,
      retry,
    }: { hits: AddHit[]; loading: boolean; error: unknown; retry: () => void },
  ) => (
    <CommandGroup
      className={GROUP}
      heading={<Heading label={label} {...(loading || error ? {} : { count: hits.length })} />}
    >
      {error ? (
        <ErrorState
          className="border-none"
          message={errorMessage(error, `Couldn't search ${label.split(" ")[0]}.`)}
          onRetry={retry}
        />
      ) : loading ? (
        <GroupSkeleton />
      ) : hits.length === 0 ? (
        <p className="px-2 py-2 text-small text-muted-foreground">Nothing matched “{debounced}”.</p>
      ) : (
        hits.map(addRow)
      )}
    </CommandGroup>
  );

  return (
    <>
      <Command
        shouldFilter={false}
        loop
        label="Command palette"
        value={selected}
        onValueChange={setSelected}
        className={cn("rounded-none border-none", phone ? "bg-background" : "bg-card")}
      >
        {phone ? (
          <div className="flex shrink-0 items-center gap-2 px-4 pt-3 pb-2">
            <div className="min-w-0 flex-1 [&_[data-slot=command-input-wrapper]]:h-11 [&_[data-slot=command-input-wrapper]]:rounded-lg [&_[data-slot=command-input-wrapper]]:border [&_[data-slot=command-input-wrapper]]:border-input [&_[data-slot=command-input-wrapper]]:px-3 [&_[data-slot=command-input-wrapper]]:py-0 [&_[data-slot=command-input-wrapper]>kbd]:hidden [&_[data-slot=command-input-wrapper]>svg]:text-foreground [&_[data-slot=command-input]]:text-body-m">
              <CommandInput
                autoFocus
                value={query}
                onValueChange={setQuery}
                placeholder="Search library, or jump to…"
              />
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
          <CommandInput
            autoFocus
            value={query}
            onValueChange={setQuery}
            placeholder="Search library, or jump to…"
            className="text-body-m"
          />
        )}
        <CommandList className={cn(phone ? "max-h-none flex-1 px-2" : "max-h-[60vh]")}>
          {active && (libraryLoading || libraryError || libraryHits.length > 0) ? (
            <CommandGroup className={GROUP} heading={<Heading label="Library" />}>
              {libraryError ? (
                <ErrorState
                  className="border-none"
                  message="Couldn't search your library."
                  onRetry={retryLibrary}
                />
              ) : libraryLoading ? (
                <GroupSkeleton />
              ) : (
                libraryHits.map((hit) => (
                  <CommandItem
                    key={hit.key}
                    value={hit.key}
                    onSelect={() => go(hit.href)}
                    className={ITEM}
                  >
                    <Thumb url={hit.imageUrl} kind={hit.kind} phone={phone} />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate font-medium">{hit.title}</span>
                      <span className="block truncate text-small text-muted-foreground">
                        {hit.caption}
                      </span>
                    </span>
                    {hit.chip ? <StatusChip status={hit.chip} /> : null}
                  </CommandItem>
                ))
              )}
            </CommandGroup>
          ) : null}

          {active && tmdbAsked ? providerGroup("TMDB · movies and series", tmdb) : null}
          {active && musicbrainzAsked
            ? providerGroup("MusicBrainz · artists and albums", musicbrainz)
            : null}
          {active && !(tmdbAsked && (musicbrainzAsked || musicDisabled)) ? (
            <CommandGroup className={GROUP}>
              {tmdbAsked
                ? null
                : providerRow(TMDB_ROW, Film, "Search TMDB for", "Movies and series")}
              {musicbrainzAsked || musicDisabled
                ? null
                : providerRow(
                    MUSICBRAINZ_ROW,
                    Disc3,
                    "Search MusicBrainz for",
                    "Artists and albums",
                  )}
            </CommandGroup>
          ) : null}

          {settingsHits.length > 0 ? (
            <CommandGroup className={GROUP} heading={<Heading label="Settings" />}>
              {settingsHits.map((entry: SettingsEntry) => (
                <CommandItem
                  key={entry.id}
                  value={`setting:${entry.id}`}
                  onSelect={() => go(settingsHref(entry.page, entry.anchor))}
                  className={ITEM}
                >
                  <Settings />
                  <span className="truncate">{entry.label}</span>
                  <span className="ml-auto shrink-0 text-small text-muted-foreground">
                    {settingsPageLabel(entry)}
                  </span>
                </CommandItem>
              ))}
            </CommandGroup>
          ) : null}

          {navMatches.length > 0 || actions.length > 0 ? (
            <CommandGroup
              className={GROUP}
              heading={<Heading label={active ? "Actions" : "Go to"} />}
            >
              {navMatches.map((cmd) => (
                <CommandItem
                  key={cmd.id}
                  value={cmd.id}
                  onSelect={() => go(cmd.to)}
                  className={ITEM}
                >
                  <cmd.icon />
                  <span>{cmd.label}</span>
                </CommandItem>
              ))}
              {actions.map((action) => (
                <CommandItem
                  key={action.id}
                  value={action.id}
                  onSelect={action.run}
                  className={ITEM}
                >
                  <action.icon />
                  <span>{action.label}</span>
                </CommandItem>
              ))}
            </CommandGroup>
          ) : null}
        </CommandList>
        {phone ? null : <PaletteFooter enterHint={enterHint} />}
      </Command>

      <ReleaseSearchDialog query={releaseQuery} onClose={() => setReleaseQuery(null)} />
    </>
  );
}

// Hosts `ReleasePicker` `query` target in a dialog so the palette's advanced affordance reaches free-text release search without inlining release rows into the palette itself or re-mounting the retired `/admin/search` page.
function ReleaseSearchDialog({ query, onClose }: { query: string | null; onClose: () => void }) {
  const open = query !== null;
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          onClose();
        }
      }}
    >
      <DialogContent scrollBody className="max-w-3xl sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>Search releases</DialogTitle>
          <DialogDescription>Free-text search across the enabled indexers.</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {open ? (
            <ReleasePicker target={{ kind: "query", text: query }} showQueryControls />
          ) : null}
        </DialogBody>
      </DialogContent>
    </Dialog>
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
            : "top-0 left-0 flex h-dvh max-h-none max-w-none translate-x-0 translate-y-0 flex-col rounded-none border-0 bg-background pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) sm:max-w-none [&>[data-slot=command]]:min-h-0 [&>[data-slot=command]]:flex-1",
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
