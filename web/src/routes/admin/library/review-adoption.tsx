import type { AlbumAdoption } from "@/lib/api";
import { formatCountOf } from "@/lib/format";

const FILES = { one: "file", many: "files" } as const;

function recordedLine(adoption: AlbumAdoption): string {
  const recorded = `Recorded ${formatCountOf(adoption.recorded, FILES)}`;
  if (adoption.already_recorded === 0) return `${recorded}.`;
  const already = formatCountOf(adoption.already_recorded, { one: "file was", many: "files were" });
  return `${recorded}; ${already} already recorded.`;
}

/** What an album Adopt recorded, left out and monitors, as its toast describes it. */
export function AdoptionDetail({ adoption }: { adoption: AlbumAdoption }) {
  const monitoring = adoption.monitored ? "The album is monitored." : "The album is not monitored.";
  return (
    <div className="flex flex-col gap-1">
      <p>{recordedLine(adoption)}</p>
      {adoption.removed > 0 ? (
        <p>{`Deleted ${formatCountOf(adoption.removed, { one: "duplicate file", many: "duplicate files" })}.`}</p>
      ) : null}
      {adoption.unrecorded.length > 0 ? (
        <>
          <p>{`Left out ${formatCountOf(adoption.unrecorded.length, FILES)}:`}</p>
          <ul className="flex flex-col gap-0.5">
            {adoption.unrecorded.map((left) => (
              <li key={left.file} className="wrap-anywhere">
                <span className="text-foreground">{left.file}</span>
                {`: ${left.reason}`}
              </li>
            ))}
          </ul>
        </>
      ) : null}
      <p>{monitoring}</p>
    </div>
  );
}
