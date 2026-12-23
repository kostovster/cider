import type { RootFolderHardlinkView, RootFolderView } from "@/lib/api";
import {
  dotJoin,
  formatBytes,
  formatClock,
  formatCountOf,
  formatList,
  formatUnixDayMonth,
} from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { unreachable } from "@/lib/utils";

export function storedHere(folder: RootFolderView): string {
  return formatCountOf(folder.title_count, MEDIA[folder.media_type]);
}

function freeSpace(folder: RootFolderView): string | null {
  return folder.free_bytes === null ? null : `${formatBytes(folder.free_bytes)} free`;
}

export function rootLine(folder: RootFolderView): string {
  return dotJoin([
    MEDIA[folder.media_type].label,
    storedHere(folder),
    formatBytes(folder.size_bytes),
    freeSpace(folder),
  ]);
}

export function clientReason(check: RootFolderHardlinkView): string {
  const downloads = check.downloads === null ? "" : ` (${check.downloads})`;
  switch (check.state) {
    case "linked":
      return check.downloads === null
        ? "same filesystem as its downloads"
        : `downloads in ${check.downloads}, same filesystem`;
    case "copies":
    case "copies_accepted":
      return `different filesystem than ${check.client}'s downloads${downloads}`;
    case "untested":
      return check.reason ?? "not tested";
    default:
      return unreachable(check.state, `unknown hardlink state: ${JSON.stringify(check.state)}`);
  }
}

export function copies(folder: RootFolderView): boolean {
  return folder.state === "ready" && folder.hardlink.some((check) => check.state === "copies");
}

export function costSentence(folder: RootFolderView): string {
  const clients = folder.hardlink
    .filter((check) => check.state === "copies")
    .map((check) => check.client);
  const verb = clients.length === 1 ? "downloads" : "download";
  return `${formatList(clients)} ${verb} to another filesystem, so each import here is a full copy.`;
}

export function deleteRefusal(folder: RootFolderView): string | null {
  if (folder.title_count === 0) {
    return null;
  }
  const verb = folder.title_count === 1 ? "is" : "are";
  return `${storedHere(folder)} ${verb} stored here. Move them to another root folder or delete them first.`;
}

export function checkedAt(folders: readonly RootFolderView[]): number | null {
  return folders.find((folder) => folder.hardlink_checked_at !== null)?.hardlink_checked_at ?? null;
}

export function checkedText(at: number): string {
  return `${formatUnixDayMonth(at)}, ${formatClock(at)}`;
}
