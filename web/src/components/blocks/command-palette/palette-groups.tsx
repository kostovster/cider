import type { MusicGroup } from "@/lib/addTitle";
import { isLibraryOff } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { cn } from "@/lib/utils";
import type { Command } from "@/components/blocks/command-palette/commands";
import type { SettingCommand } from "@/components/blocks/command-palette/palette-commands";
import type {
  ProviderSearch,
  usePaletteProviders,
} from "@/components/blocks/command-palette/palette-providers";
import { GROUP, Heading, ITEM, KBD } from "@/components/blocks/command-palette/parts";
import { ProviderGroup } from "@/components/blocks/command-palette/provider-group";
import { pickValue, wholeValue } from "@/components/blocks/command-palette/rows";
import { CommandGroup, CommandItem } from "@/components/ui/command";

export function ActionsGroup({ words, actions }: { words: string; actions: readonly Command[] }) {
  if (actions.length === 0) {
    return null;
  }
  return (
    <CommandGroup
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
  );
}

export function SettingsGroup({ settings }: { settings: readonly SettingCommand[] }) {
  if (settings.length === 0) {
    return null;
  }
  return (
    <CommandGroup className={GROUP} heading={<Heading label="Settings" />}>
      {settings.map(({ value, label, icon: Icon, page, run }) => (
        <CommandItem key={value} value={value} onSelect={run} className={ITEM}>
          <Icon />
          <span className="truncate">{label}</span>
          <span className="ml-auto shrink-0 text-small text-muted-foreground">{page}</span>
        </CommandItem>
      ))}
    </CommandGroup>
  );
}

export function SearchesGroup({
  words,
  searches,
  selected,
}: {
  words: string;
  searches: readonly ProviderSearch[];
  selected: string | null;
}) {
  if (searches.length === 0) {
    return null;
  }
  return (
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
  );
}

/** What the providers asked have answered; `onSelect` takes the row to go on from. */
export function ProviderResults({
  words,
  answers: { providers, tmdb, musicbrainz, music, showWhole },
  onSelect,
  onLeave,
}: {
  words: string;
  answers: ReturnType<typeof usePaletteProviders>;
  onSelect: (value: string) => void;
  onLeave: () => void;
}) {
  const showAll = ({ kind, picks, shown }: MusicGroup) => {
    const next = picks[shown];
    showWhole(kind);
    if (next !== undefined) {
      onSelect(pickValue(next));
    }
  };
  return (
    <>
      {providers.includes("tmdb") ? (
        <ProviderGroup
          provider="TMDB"
          titles="movies and series"
          media="movies"
          answer={tmdb}
          nothing={`Nothing matched “${words}”.`}
          onLeave={onLeave}
        />
      ) : null}
      {!providers.includes("musicbrainz") ? null : isLibraryOff(musicbrainz.artist.error) ? (
        <ProviderGroup
          provider="MusicBrainz"
          titles="artists and albums"
          media="music"
          answer={musicbrainz.artist}
          nothing=""
          onLeave={onLeave}
        />
      ) : (
        music.map((group) => (
          <ProviderGroup
            key={group.kind}
            provider="MusicBrainz"
            titles={`${group.kind}s`}
            media="music"
            answer={{ ...musicbrainz[group.kind], picks: group.picks }}
            nothing={`No ${group.kind} matched “${words}”.`}
            fold={{
              shown: group.shown,
              value: wholeValue(group.kind),
              label: `Show all ${formatCount(group.picks.length)} ${group.kind}s`,
              onOpen: () => showAll(group),
            }}
            onLeave={onLeave}
          />
        ))
      )}
    </>
  );
}
