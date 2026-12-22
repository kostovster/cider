import { errorMessage, isLibraryOff } from "@/lib/api";
import type { LibraryMediaView } from "@/lib/api";
import { pickKind } from "@/lib/addTitle";
import type { AddPick } from "@/store/add-title";
import {
  GROUP,
  GroupSkeleton,
  Heading,
  ITEM,
  TitleRow,
} from "@/components/blocks/command-palette/parts";
import type { ProviderAnswer } from "@/components/blocks/command-palette/provider-search";
import { caption, pickValue } from "@/components/blocks/command-palette/rows";
import { LibraryOff } from "@/components/blocks/library-off";
import { ErrorState } from "@/components/primitives/error-state";
import { CommandGroup, CommandItem } from "@/components/ui/command";

const KIND_WORD = { movie: "Movie", series: "Series", artist: "Artist", album: "Album" } as const;

function pickRow(pick: AddPick): { title: string; caption: string; imageUrl: string | null } {
  const word = KIND_WORD[pickKind(pick)];
  if (pick.kind !== "artist") {
    const { title, year, poster_url } = pick.candidate;
    return { title, caption: caption(word, year), imageUrl: poster_url ?? null };
  }
  const { candidate } = pick;
  return "release_type" in candidate
    ? {
        title: candidate.title,
        caption: caption(word, candidate.artist_name, candidate.year),
        imageUrl: candidate.cover_art_url,
      }
    : { title: candidate.name, caption: caption(word, candidate.disambiguation), imageUrl: null };
}

function PickRow({ pick, onPick }: { pick: AddPick; onPick: (pick: AddPick) => void }) {
  const { library } = pick.candidate;
  return (
    <TitleRow
      value={pickValue(pick)}
      kind={pickKind(pick)}
      {...pickRow(pick)}
      onSelect={() => onPick(pick)}
    >
      {library === null ? (
        <span className="shrink-0 text-small text-link">Add</span>
      ) : (
        <span className="shrink-0 text-small text-muted-foreground">
          {library.held ? "In library" : "Already added"}
        </span>
      )}
    </TitleRow>
  );
}

/** The titles a group shows until all are asked for, and the row that asks. */
export interface Fold {
  readonly shown: number;
  readonly value: string;
  readonly label: string;
  readonly onOpen: () => void;
}

/** One provider's answer: its titles, or why there are none. */
export function ProviderGroup({
  provider,
  titles,
  media,
  answer,
  nothing,
  fold = null,
  onPick,
  onLeave,
}: {
  provider: string;
  titles: string;
  media: LibraryMediaView;
  answer: ProviderAnswer;
  nothing: string;
  fold?: Fold | null;
  onPick: (pick: AddPick) => void;
  onLeave: () => void;
}) {
  const { picks, loading, error, retry } = answer;
  const shown = fold === null ? picks : picks.slice(0, fold.shown);
  return (
    <CommandGroup
      className={GROUP}
      heading={
        <Heading
          label={`${provider} · ${titles}`}
          {...(loading || error ? {} : { count: picks.length })}
        />
      }
    >
      {isLibraryOff(error) ? (
        <LibraryOff media={media} onLeave={onLeave} />
      ) : error ? (
        <ErrorState
          className="border-none"
          message={errorMessage(error, `Couldn't search ${provider}.`)}
          onRetry={retry}
        />
      ) : loading ? (
        <GroupSkeleton />
      ) : picks.length === 0 ? (
        <p className="px-2 py-2 text-small text-muted-foreground">{nothing}</p>
      ) : (
        shown.map((pick) => <PickRow key={pickValue(pick)} pick={pick} onPick={onPick} />)
      )}
      {fold !== null && picks.length > shown.length ? (
        <CommandItem value={fold.value} onSelect={fold.onOpen} className={ITEM}>
          <span className="text-link">{fold.label}</span>
        </CommandItem>
      ) : null}
    </CommandGroup>
  );
}
