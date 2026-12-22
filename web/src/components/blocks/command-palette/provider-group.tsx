import { useNavigate } from "react-router";

import { libraryPath, pickKind } from "@/lib/addTitle";
import { errorMessage, isLibraryOff } from "@/lib/api";
import type { LibraryMediaView } from "@/lib/api";
import { useUiStore } from "@/store";
import type { AddPick } from "@/store/add-title";
import { AddWord } from "@/components/blocks/add-title/add-word";
import { PartialResults } from "@/components/blocks/add-title/partial-results";
import { useAddTitle } from "@/components/blocks/add-title/use-add-title";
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

// It opens the title the library has, else adds it, or hands it to the Add dialog to ask.
function PickRow({ pick, onLeave }: { pick: AddPick; onLeave: () => void }) {
  const navigate = useNavigate();
  const openAddPick = useUiStore((s) => s.openAddPick);
  const { choose, adding, refusal } = useAddTitle(pick, {
    onAdded: onLeave,
    onAsk: () => {
      onLeave();
      openAddPick(pick);
    },
  });
  const held = libraryPath(pick);
  const handleSelect = () => {
    if (held === null) {
      choose();
      return;
    }
    onLeave();
    navigate(held);
  };
  return (
    <>
      <TitleRow
        value={pickValue(pick)}
        kind={pickKind(pick)}
        {...pickRow(pick)}
        onSelect={handleSelect}
      >
        <AddWord pick={pick} adding={adding} />
      </TitleRow>
      {refusal === null ? null : (
        <p role="alert" className="px-2 pb-2 text-small text-status-failed">
          {refusal}
        </p>
      )}
    </>
  );
}

// How many titles a group shows until all are asked for, and the row that asks.
interface Fold {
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
  onLeave,
}: {
  provider: string;
  titles: string;
  media: LibraryMediaView;
  answer: ProviderAnswer;
  nothing: string;
  fold?: Fold | null;
  onLeave: () => void;
}) {
  const { picks, loading, error, partialError, retry } = answer;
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
        <>
          {partialError === null ? null : <PartialResults message={partialError} onRetry={retry} />}
          {shown.map((pick) => (
            <PickRow key={pickValue(pick)} pick={pick} onLeave={onLeave} />
          ))}
        </>
      )}
      {fold !== null && picks.length > shown.length ? (
        <CommandItem value={fold.value} onSelect={fold.onOpen} className={ITEM}>
          <span className="text-link">{fold.label}</span>
        </CommandItem>
      ) : null}
    </CommandGroup>
  );
}
