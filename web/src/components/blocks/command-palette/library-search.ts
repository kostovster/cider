import { useQuery } from "@tanstack/react-query";

import type { PickKind } from "@/lib/addTitle";
import { api } from "@/lib/api";
import type { LibraryHitView } from "@/lib/api";
import { releaseYear } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import type { ChipStatus } from "@/lib/status/chip";
import { albumChip, artistChip, movieChip, seriesChip } from "@/lib/status/library";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";
import { caption } from "@/components/blocks/command-palette/rows";

/** A library title as the palette lists it. */
export interface LibraryHit extends Pick<LibraryHitView, "match" | "held"> {
  readonly value: string;
  readonly kind: PickKind;
  readonly href: string;
  readonly title: string;
  readonly caption: string;
  readonly imageUrl: string | null;
  readonly chip: ChipStatus | null;
}

type Shown = Omit<LibraryHit, "match" | "held" | "value" | "kind" | "href">;

function shown({ title }: LibraryHitView): Shown {
  switch (title.kind) {
    case "movie":
      return {
        title: title.title,
        caption: caption("Movie", title.year),
        imageUrl: title.poster_url ?? null,
        chip: movieChip(title),
      };
    case "series":
      return {
        title: title.title,
        caption: caption("Series", title.year),
        imageUrl: title.poster_url ?? null,
        chip: seriesChip(title, { progress: null }),
      };
    case "artist":
      return {
        title: title.name,
        caption: "Artist",
        imageUrl: title.image_url ?? null,
        chip: artistChip(title, { progress: null }),
      };
    case "album":
      return {
        title: title.title,
        caption: caption("Album", title.artist_name, releaseYear(title.released_at)),
        imageUrl: title.cover_art_url ?? null,
        chip: albumChip(title, { progress: null }),
      };
    default:
      return unreachable(title, `Unknown library title: ${JSON.stringify(title)}`);
  }
}

function libraryHit(hit: LibraryHitView): LibraryHit {
  const { kind, id } = hit.title;
  return {
    ...shown(hit),
    match: hit.match,
    held: hit.held,
    kind,
    value: `${kind}:${id}`,
    href: titlePath(kind, id),
  };
}

/** The library's titles named by `words`, best first; asks nothing for none. */
export function useLibrarySearch(words: string) {
  const search = useQuery({
    queryKey: queryKeys.librarySearch(words),
    queryFn: ({ signal }) => api.searchLibrary(words, signal),
    enabled: words !== "",
  });
  return {
    hits: (search.data ?? []).map(libraryHit),
    loading: search.isLoading,
    failed: search.isError,
    // refetch never rejects; a failure renders the group's error state again.
    retry: () => void search.refetch(),
  };
}
