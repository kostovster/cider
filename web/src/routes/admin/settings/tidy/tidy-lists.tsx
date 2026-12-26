import { useState, type ReactNode } from "react";

import type { LibraryLayoutView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { leftOutWords, stayWords } from "@/lib/tidy";
import { cn, unreachable } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { LensChips } from "@/components/blocks/lens-chips";

type Show = "folders" | "song_names" | "staying";

const PAGE = 50;

// One markup for both layouts: a line stacks, and stands in columns where the list has the room.
const LINE =
  "flex flex-col gap-0.5 border-b border-border px-4 py-3 last:border-b-0 @min-[40rem]:grid @min-[40rem]:items-start @min-[40rem]:gap-5 @min-[40rem]:py-2.5";

const LISTS = {
  folders: {
    grid: "@min-[40rem]:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_4rem]",
    heads: ["Folder today", "New folder", "Songs"],
    empty: "No album gets another folder.",
  },
  song_names: {
    grid: "@min-[40rem]:grid-cols-[minmax(0,1fr)_minmax(0,1.15fr)_minmax(0,1fr)_4rem]",
    heads: ["Folder", "First song today", "New name", "Songs"],
    empty: "No album gets new song names alone.",
  },
  staying: {
    grid: "@min-[40rem]:grid-cols-2",
    heads: ["Folder", "Why it stays"],
    empty: "No album has to stay as it is.",
  },
} as const satisfies Record<Show, { grid: string; heads: readonly string[]; empty: string }>;

function Was({ path }: { path: string }) {
  return (
    <span className="block font-mono text-caption wrap-anywhere text-muted-foreground @min-[40rem]:text-small">
      {path}{" "}
    </span>
  );
}

function Becomes({ path }: { path: string }) {
  return (
    <span className="block text-small wrap-anywhere">
      <span aria-hidden className="mr-1.5 text-muted-foreground @min-[40rem]:hidden">
        →
      </span>
      <span className="sr-only">becomes </span>
      <span className="font-mono">{path} </span>
    </span>
  );
}

function Songs({ count }: { count: number }) {
  return (
    <span className="text-caption text-muted-foreground @min-[40rem]:text-right @min-[40rem]:text-small @min-[40rem]:tabular-nums">
      {formatCount(count)}
      <span className="@min-[40rem]:sr-only"> {count === 1 ? "song" : "songs"}</span>
    </span>
  );
}

function lines(plan: LibraryLayoutView, show: Show, shown: number): ReactNode {
  const line = cn(LINE, LISTS[show].grid);
  switch (show) {
    case "folders":
      return plan.folders.slice(0, shown).map((album) => (
        <li key={album.album_id} className={line}>
          <span>
            {album.old_folders.map((folder) => (
              <Was key={folder} path={folder} />
            ))}
          </span>
          <Becomes path={album.folder} />
          <Songs count={album.songs} />
        </li>
      ));
    case "song_names":
      return plan.song_names.slice(0, shown).map((album) => (
        <li key={album.album_id} className={line}>
          <span className="text-small font-medium wrap-anywhere @min-[40rem]:font-mono @min-[40rem]:font-normal">
            {album.folder}{" "}
          </span>
          <Was path={album.old_name} />
          <Becomes path={album.new_name} />
          <Songs count={album.songs} />
        </li>
      ));
    case "staying":
      return plan.staying.slice(0, shown).map((album) => (
        <li key={album.album_id} className={line}>
          <span className="font-mono text-small wrap-anywhere">{album.folder} </span>
          <span className="text-small wrap-anywhere text-muted-foreground">
            {stayWords(album.reason)}
          </span>
        </li>
      ));
    default:
      return unreachable(show, `unknown list: ${String(show)}`);
  }
}

function AlbumList({
  plan,
  show,
  shown,
  onShowMore,
}: {
  plan: LibraryLayoutView;
  show: Show;
  shown: number;
  onShowMore: () => void;
}) {
  const layout = useLayout();
  const { grid, heads, empty } = LISTS[show];
  if (plan[show].length === 0) {
    return (
      <p className="py-6 text-center text-body-m text-muted-foreground lg:text-body">{empty}</p>
    );
  }
  const left = Math.max(0, plan[show].length - shown);
  const next = Math.min(left, PAGE);
  return (
    <div
      className={cn(
        "border-border bg-card",
        layout === "desktop" ? "rounded-lg border shadow-card" : "-mx-4 border-y",
      )}
    >
      <ul role="list" aria-label="Albums" className="@container">
        <li
          aria-hidden
          className={cn(
            LINE,
            grid,
            "min-h-10 text-caption font-medium text-muted-foreground @max-[40rem]:hidden @min-[40rem]:items-center @min-[40rem]:py-0",
          )}
        >
          {heads.map((head) => (
            <span key={head} className={head === "Songs" ? "text-right" : undefined}>
              {head}
            </span>
          ))}
        </li>
        {lines(plan, show, shown)}
      </ul>
      {left === 0 ? null : (
        <button
          type="button"
          onClick={onShowMore}
          className="flex min-h-14 w-full items-center justify-center border-t border-border px-4 text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset lg:min-h-12 lg:text-body"
        >
          {left > PAGE
            ? `Show ${formatCount(next)} more · ${formatCount(left)} left`
            : `Show ${formatCount(next)} more`}
        </button>
      )}
    </div>
  );
}

/** What a tidy-up would do with the music folders, in three lists, and the folders left out of it. */
export function TidyLists({ plan }: { plan: LibraryLayoutView }) {
  const [picked, setPicked] = useState<Show | null>(null);
  const [shown, setShown] = useState<Record<Show, number>>({
    folders: PAGE,
    song_names: PAGE,
    staying: PAGE,
  });
  const show = picked ?? (plan.folders.length > 0 ? "folders" : "song_names");
  const chips = [
    { value: "folders", label: "Folders", count: plan.folders.length },
    { value: "song_names", label: "Song names", count: plan.song_names.length },
    { value: "staying", label: "Staying", count: plan.staying.length },
  ] as const;
  return (
    <>
      <LensChips label="Show" lenses={chips} value={show} onChange={setPicked} />
      {plan.left_out.folders.length === 0 ? null : (
        <div className="flex flex-col gap-1 text-small text-muted-foreground">
          {plan.left_out.folders.map(({ path, reason }) => (
            <p key={path} className="wrap-anywhere">
              <span className="font-mono">{path}</span> {leftOutWords(reason)}
            </p>
          ))}
        </div>
      )}
      <AlbumList
        plan={plan}
        show={show}
        shown={shown[show]}
        onShowMore={() => setShown((all) => ({ ...all, [show]: all[show] + PAGE }))}
      />
    </>
  );
}
