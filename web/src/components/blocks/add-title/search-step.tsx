import { Search } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { CandidateRow } from "@/components/blocks/add-title/candidate-row";
import { candidateKey, type KindCopy } from "@/components/blocks/add-title/pick";
import { EmptyState } from "@/components/primitives/empty-state";
import { ErrorState } from "@/components/primitives/error-state";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import type { AddPick } from "@/store/add-title";

export function SearchStep({
  copy,
  draft,
  onDraftChange,
  onSubmit,
  off,
  hasQuery,
  loading,
  error,
  partialError,
  picks,
  onRetry,
  onSelect,
}: {
  copy: KindCopy;
  /** Shown in place of the results while the library is off. */
  off: React.ReactNode;
  draft: string;
  onDraftChange: (value: string) => void;
  onSubmit: (event: React.SubmitEvent<HTMLFormElement>) => void;
  hasQuery: boolean;
  loading: boolean;
  error: unknown;
  partialError: string | null;
  picks: AddPick[];
  onRetry: () => void;
  onSelect: (pick: AddPick) => void;
}) {
  return (
    <div className="flex flex-col gap-4 px-4.5 py-4">
      <form className="flex items-end gap-3" onSubmit={onSubmit}>
        <div className="flex flex-1 flex-col gap-1.5">
          <Label htmlFor="add-title-query">{copy.searchLabel}</Label>
          <Input
            id="add-title-query"
            value={draft}
            onChange={(event) => onDraftChange(event.target.value)}
            placeholder={copy.searchPlaceholder}
            autoFocus
          />
        </div>
        <Button type="submit">Search</Button>
      </form>

      {hasQuery && !loading && partialError ? (
        <p className="rounded-md border border-status-failed/40 bg-status-failed/10 px-3 py-2 text-xs text-foreground">
          {partialError}
        </p>
      ) : null}

      <div className="max-h-[46vh] overflow-y-auto">
        {off ?? (
          <SearchResults
            copy={copy}
            hasQuery={hasQuery}
            loading={loading}
            error={error}
            picks={picks}
            onRetry={onRetry}
            onSelect={onSelect}
          />
        )}
      </div>
    </div>
  );
}

function SearchResults({
  copy,
  hasQuery,
  loading,
  error,
  picks,
  onRetry,
  onSelect,
}: {
  copy: KindCopy;
  hasQuery: boolean;
  loading: boolean;
  error: unknown;
  picks: AddPick[];
  onRetry: () => void;
  onSelect: (pick: AddPick) => void;
}) {
  if (!hasQuery) {
    return (
      <EmptyState
        icon={Search}
        variant="first-run"
        title={copy.promptTitle}
        description={copy.promptDescription}
      />
    );
  }
  if (loading) {
    return <CandidateListSkeleton />;
  }
  if (error) {
    return <ErrorState message={errorMessage(error, "Lookup failed.")} onRetry={onRetry} />;
  }
  if (picks.length === 0) {
    return (
      <EmptyState
        icon={Search}
        variant="zero-results"
        title="No matches"
        description="Try a different or more specific search term."
      />
    );
  }
  return (
    <ul className="flex flex-col gap-1">
      {picks.map((pick) => (
        <li key={candidateKey(pick.candidate)}>
          <CandidateRow
            candidate={pick.candidate}
            kind={pick.kind}
            onSelect={() => onSelect(pick)}
          />
        </li>
      ))}
    </ul>
  );
}

function CandidateListSkeleton() {
  return (
    <div data-testid="candidate-list-skeleton" aria-hidden className="flex flex-col gap-1">
      {Array.from({ length: 4 }, (_, index) => (
        <div key={index} className="flex items-center gap-3.5 px-2.5 py-2.5">
          <Skeleton className="h-15 w-10 shrink-0 rounded-sm" />
          <div className="flex flex-1 flex-col gap-2">
            <Skeleton className="h-4 w-1/2" />
            <Skeleton className="h-3 w-3/4" />
          </div>
        </div>
      ))}
    </div>
  );
}
