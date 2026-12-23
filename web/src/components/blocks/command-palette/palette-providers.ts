import { useState } from "react";
import { Disc3, Film } from "lucide-react";

import { musicGroups, type MusicGroup } from "@/lib/addTitle";
import type { AddPick } from "@/store/add-title";
import type { Command } from "@/components/blocks/command-palette/commands";
import {
  useMusicbrainzSearch,
  useTmdbSearch,
} from "@/components/blocks/command-palette/provider-search";

type Provider = "tmdb" | "musicbrainz";

/** A row that asks a provider for the words typed. */
export interface ProviderSearch extends Command {
  readonly provider: Provider;
  readonly scope: string;
}

const PROVIDER_SEARCHES: readonly Omit<ProviderSearch, "run">[] = [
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

/**
 * The providers asked for `words`, in the order they were asked, with what each answered and
 * the rows that ask the others. Other words start over, their MusicBrainz groups folded.
 */
export function usePaletteProviders(words: string) {
  const [asked, setAsked] = useState<Under<Provider>>(NONE);
  const [opened, setOpened] = useState<Under<MusicGroup["kind"]>>(NONE);
  const providers = under(asked, words);
  const wholeGroups = under(opened, words);

  const tmdb = useTmdbSearch(words, providers.includes("tmdb"));
  const musicbrainz = useMusicbrainzSearch(words, providers.includes("musicbrainz"));
  const music = musicGroups(words, {
    artists: musicbrainz.artist.picks,
    albums: musicbrainz.album.picks,
  }).map((group) => ({
    ...group,
    shown: wholeGroups.includes(group.kind) ? group.picks.length : group.shown,
  }));
  const shown: Readonly<Record<Provider, readonly AddPick[]>> = {
    tmdb: tmdb.picks,
    musicbrainz: music.flatMap((group) => group.picks.slice(0, group.shown)),
  };
  const searches = PROVIDER_SEARCHES.filter(
    ({ provider }) => words !== "" && !providers.includes(provider),
  ).map((search): ProviderSearch => ({
    ...search,
    run: () => setAsked({ words, values: [...providers, search.provider] }),
  }));
  const last = providers.at(-1);
  return {
    providers,
    tmdb,
    musicbrainz,
    music,
    searches,
    picks: [...shown.tmdb, ...shown.musicbrainz],
    firstPick: last === undefined ? undefined : shown[last][0],
    asking: [tmdb, musicbrainz.artist, musicbrainz.album].some(({ loading }) => loading),
    showWhole: (kind: MusicGroup["kind"]) => setOpened({ words, values: [...wholeGroups, kind] }),
  };
}
