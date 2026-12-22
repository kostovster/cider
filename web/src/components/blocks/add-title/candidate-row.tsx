import { ChevronRight } from "lucide-react";

import { artistInitial, releaseTypeSingularLabel } from "@/lib/musicMeta";
import { RowThumb } from "@/components/blocks/list-row";
import {
  albumSecondary,
  artistSecondary,
  isAlbumCandidate,
  isArtistCandidate,
  type Candidate,
} from "@/components/blocks/add-title/pick";
import type { AddTitleKind } from "@/store/add-title";

export function CandidateRow({
  candidate,
  kind,
  onSelect,
}: {
  candidate: Candidate;
  kind: AddTitleKind;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onSelect}
      className="flex w-full items-center gap-3.5 rounded-md px-2.5 py-2.5 text-left transition-colors outline-none hover:bg-sidebar-accent focus-visible:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-ring hover:[&_.text-muted-foreground]:text-foreground focus-visible:[&_.text-muted-foreground]:text-foreground"
    >
      {isAlbumCandidate(candidate) ? (
        <>
          <RowThumb
            thumb={{ shape: "cover", src: candidate.cover_art_url, alt: "", fallback: "disc" }}
          />
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">
              {candidate.title}
              {candidate.year ? (
                <span className="font-normal text-muted-foreground"> · {candidate.year}</span>
              ) : null}
            </p>
            <p className="truncate text-xs text-muted-foreground">{albumSecondary(candidate)}</p>
          </div>
          <span className="shrink-0 rounded-sm border border-border px-1.5 py-0.5 text-[10px] tracking-wide text-muted-foreground uppercase">
            {releaseTypeSingularLabel(candidate.release_type)}
          </span>
        </>
      ) : isArtistCandidate(candidate) ? (
        <>
          <div
            className="flex size-11 shrink-0 items-center justify-center rounded-full border border-border bg-accent text-base font-semibold text-accent-foreground"
            aria-hidden
          >
            {artistInitial(candidate.name)}
          </div>
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">{candidate.name}</p>
            {artistSecondary(candidate) ? (
              <p className="truncate text-xs text-muted-foreground">{artistSecondary(candidate)}</p>
            ) : null}
          </div>
          <span className="shrink-0 rounded-sm border border-border px-1.5 py-0.5 text-[10px] tracking-wide text-muted-foreground uppercase">
            Artist
          </span>
        </>
      ) : (
        <>
          <RowThumb
            thumb={{
              shape: "poster",
              src: candidate.poster_url ?? null,
              alt: "",
              fallback: kind === "series" ? "tv" : "film",
            }}
          />
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">
              {candidate.title}
              {candidate.year ? (
                <span className="font-normal text-muted-foreground"> · {candidate.year}</span>
              ) : null}
            </p>
            {candidate.overview ? (
              <p className="line-clamp-2 text-xs text-muted-foreground">{candidate.overview}</p>
            ) : null}
          </div>
        </>
      )}
      <ChevronRight className="size-4 shrink-0 text-muted-foreground" aria-hidden />
    </button>
  );
}
