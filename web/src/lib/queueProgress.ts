/**
 * What a queue snapshot says: its words and its list order, and the live download
 * progress per title, for the download percentage in a status line and the progress bar
 * on library cards and detail pages. Each progress map holds the 0-1 mean progress of a
 * title's actively downloading queue items; a title with none is absent from it.
 */
import type { QueueItemView } from "@/lib/api";
import { formatCount } from "@/lib/format";

type QueueKind = QueueItemView["state"]["kind"];

/** What the queue reads with nothing in {@link queueParts}. */
export const NOTHING_DOWNLOADING = "Nothing downloading";

const IN_FLIGHT = ["downloading", "queued", "paused"] as const satisfies readonly QueueKind[];

const LISTED: readonly QueueKind[] = ["downloading", "relocating", "queued", "paused", "errored"];

function ofKind(items: readonly QueueItemView[], kind: QueueKind): QueueItemView[] {
  return items.filter((item) => item.state.kind === kind);
}

/** The queue in words, a part per state that holds a download: "2 downloading", "3 queued", "1 paused". */
export function queueParts(items: readonly QueueItemView[]): string[] {
  return IN_FLIGHT.flatMap((kind) => {
    const count = ofKind(items, kind).length;
    return count > 0 ? [`${formatCount(count)} ${kind}`] : [];
  });
}

/**
 * The downloads a list shows, the moving ones first: downloading, finishing, queued,
 * paused, then failed, each in the served order.
 */
export function inListOrder(items: readonly QueueItemView[]): QueueItemView[] {
  return LISTED.flatMap((kind) => ofKind(items, kind));
}

function isDownloading(item: QueueItemView): boolean {
  return item.state.kind === "downloading";
}

/**
 * Live download fraction (0–1) per movie id, from downloading queue items that
 * resolved to a movie. A movie is at most one download, but should more than
 * one item resolve to it the fractions are averaged for a single number.
 */
export function downloadProgressByMovie(items: QueueItemView[]): Map<number, number> {
  return meanByKey(items, (item) => item.movie_id);
}

/** Live download fraction (0–1) per series id: the mean over its episodes' downloading items. */
export function downloadProgressBySeries(items: QueueItemView[]): Map<number, number> {
  return meanByKey(items, (item) => item.series_id);
}

/** Live download fraction (0–1) per artist id: the mean over its albums' downloading items. */
export function downloadProgressByArtist(items: QueueItemView[]): Map<number, number> {
  return meanByKey(items, (item) => item.artist_id);
}

/**
 * Live download fraction (0–1) per album id, aggregated as the mean of the
 * downloading queue items that resolved to that album.
 */
export function downloadProgressByAlbum(items: QueueItemView[]): Map<number, number> {
  return meanByKey(items, (item) => item.album_id);
}

function meanByKey(
  items: QueueItemView[],
  key: (item: QueueItemView) => number | null | undefined,
): Map<number, number> {
  const sums = new Map<number, { total: number; count: number }>();
  for (const item of items) {
    if (!isDownloading(item)) {
      continue;
    }
    const id = key(item);
    if (id == null) {
      continue;
    }
    const acc = sums.get(id) ?? { total: 0, count: 0 };
    acc.total += item.progress;
    acc.count += 1;
    sums.set(id, acc);
  }
  const means = new Map<number, number>();
  for (const [id, { total, count }] of sums) {
    means.set(id, total / count);
  }
  return means;
}
