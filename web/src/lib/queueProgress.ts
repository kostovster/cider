/**
 * Live download progress per title from a queue snapshot, for the download
 * percentage in a status line and the progress bar on library cards and detail
 * pages. Each map holds the 0-1 mean progress of a title's actively downloading
 * queue items; a title with none is absent from it.
 */
import type { QueueItemView } from "@/lib/api";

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
