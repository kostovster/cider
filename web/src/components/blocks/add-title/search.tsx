import { useState, type KeyboardEvent } from "react";
import { Plus } from "lucide-react";

import { pickKey } from "@/lib/addTitle";
import { errorMessage, isLibraryOff } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { PickRow } from "@/components/blocks/add-title/pick-row";
import {
  useCatalogSearch,
  type CatalogGroup,
  type CatalogSearch,
} from "@/components/blocks/add-title/catalog-search";
import { PartialResults } from "@/components/blocks/add-title/partial-results";
import { KIND_COPY } from "@/components/blocks/add-title/pick-words";
import { LibraryOff } from "@/components/blocks/library-off";
import { ErrorState } from "@/components/primitives/error-state";
import { DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import type { AddPick, AddTitleKind } from "@/store/add-title";

/** The dialog's search: its field, and what the kind's provider has under the words typed. */
export function SearchStep({
  kind,
  phone,
  typed,
  words,
  onType,
  onEnter,
  onAsk,
  onLeave,
}: {
  kind: AddTitleKind;
  phone: boolean;
  typed: string;
  /** The words searched for, behind `typed` while the operator types. */
  words: string;
  onType: (typed: string) => void;
  onEnter: () => void;
  onAsk: (pick: AddPick) => void;
  onLeave: () => void;
}) {
  const { title, placeholder } = KIND_COPY[kind];
  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Enter" && !event.nativeEvent.isComposing) {
      onEnter();
    }
  };
  const field = (
    <Input
      type="search"
      autoFocus
      aria-label={placeholder}
      placeholder={placeholder}
      value={typed}
      onChange={(event) => onType(event.target.value)}
      onKeyDown={handleKeyDown}
    />
  );
  const catalog = useCatalogSearch(kind, words);
  const results =
    words === "" ? null : (
      <Results catalog={catalog} kind={kind} words={words} onAsk={onAsk} onLeave={onLeave} />
    );
  if (phone) {
    return (
      <>
        <DialogHeader chrome={false} className="sr-only">
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{placeholder}</DialogDescription>
        </DialogHeader>
        <div className="flex shrink-0 items-center gap-2 px-4 pt-3 pb-2">
          <div className="min-w-0 flex-1">{field}</div>
          <button
            type="button"
            onClick={onLeave}
            className="h-11 rounded-md px-1 text-body-m text-link outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            Cancel
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-4">{results}</div>
      </>
    );
  }
  return (
    <>
      <DialogHeader
        chrome={false}
        className="flex-row items-center gap-2.5 border-b border-border px-4.5 py-4 text-left"
      >
        <span className="text-link" aria-hidden>
          <Plus className="size-4.5" strokeWidth={2.25} />
        </span>
        <DialogTitle className="text-[15px]">{title}</DialogTitle>
        <DialogDescription className="sr-only">{placeholder}</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-4.5 py-4">
        {field}
        {results === null ? null : (
          <div className="-mx-2.5 max-h-[46vh] overflow-y-auto">{results}</div>
        )}
      </div>
    </>
  );
}

interface ResultsProps {
  kind: AddTitleKind;
  words: string;
  onAsk: (pick: AddPick) => void;
  onLeave: () => void;
}

function Results({
  catalog,
  kind,
  words,
  onAsk,
  onLeave,
}: ResultsProps & { catalog: CatalogSearch }) {
  const { groups, loading, error, partialError, retry } = catalog;
  if (loading) {
    return <ResultsSkeleton />;
  }
  if (isLibraryOff(error)) {
    return <LibraryOff media={TITLE_LIBRARY[kind]} onLeave={onLeave} />;
  }
  if (error) {
    return <ErrorState message={errorMessage(error, "Lookup failed.")} onRetry={retry} />;
  }
  const found = groups.filter(({ picks }) => picks.length > 0);
  if (found.length === 0) {
    return (
      <p className="px-2.5 py-2 text-small text-muted-foreground">Nothing matched “{words}”.</p>
    );
  }
  return (
    <>
      {partialError === null ? null : (
        <div className="px-2.5">
          <PartialResults message={partialError} onRetry={retry} />
        </div>
      )}
      {found.map((group) => (
        <Group key={group.noun} group={group} words={words} onAsk={onAsk} onLeave={onLeave} />
      ))}
    </>
  );
}

function Group({
  group: { noun, picks, shown },
  words,
  onAsk,
  onLeave,
}: Omit<ResultsProps, "kind"> & { group: CatalogGroup }) {
  const [wholeFor, setWholeFor] = useState<string | null>(null);
  const whole = wholeFor === words;
  const rows = whole ? picks : picks.slice(0, shown);
  const list = (
    <ul className="flex flex-col">
      {rows.map((pick, index) => (
        <li key={pickKey(pick)}>
          <PickRow
            pick={pick}
            focused={whole && index === shown}
            onAsk={() => onAsk(pick)}
            onLeave={onLeave}
          />
        </li>
      ))}
    </ul>
  );
  if (noun === null) {
    return list;
  }
  return (
    <section aria-label={HEADING[noun]} className="pb-2">
      <h3 className="px-2.5 py-1.5 text-caption font-medium text-muted-foreground">
        {HEADING[noun]}
      </h3>
      {list}
      {rows.length < picks.length ? (
        <button
          type="button"
          onClick={() => setWholeFor(words)}
          className="flex min-h-11 w-full items-center rounded-md px-2.5 text-left text-body text-link outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
        >
          Show all {formatCount(picks.length)} {noun}
        </button>
      ) : null}
    </section>
  );
}

const HEADING = { artists: "Artists", albums: "Albums" } as const;

const SKELETON_ROWS = 4;

function ResultsSkeleton() {
  return (
    <div data-testid="candidate-list-skeleton" aria-hidden className="flex flex-col">
      {Array.from({ length: SKELETON_ROWS }, (_, index) => (
        <div key={index} className="flex min-h-16 items-center gap-3.5 px-2.5 py-2">
          <Skeleton className="h-[60px] w-[40px] shrink-0 rounded-sm" />
          <div className="flex flex-1 flex-col gap-2">
            <Skeleton className="h-4 w-1/2" />
            <Skeleton className="h-3 w-3/4" />
          </div>
        </div>
      ))}
    </div>
  );
}
