import { useNavigate } from "react-router";

import { libraryPath, pickTitle } from "@/lib/addTitle";
import { ignoreHeldEnter } from "@/lib/heldEnter";
import { AddWord } from "@/components/blocks/add-title/add-word";
import { pickThumb, pickYear, resultLine } from "@/components/blocks/add-title/pick-words";
import { useAddTitle } from "@/components/blocks/add-title/use-add-title";
import { RowThumb } from "@/components/blocks/list-row";
import type { AddPick } from "@/store/add-title";

/** A looked-up title: a tap opens the one the library has, else adds it or asks what it needs. */
export function PickRow({
  pick,
  focused,
  onAsk,
  onLeave,
}: {
  pick: AddPick;
  /** Takes the focus as it appears. */
  focused: boolean;
  onAsk: () => void;
  onLeave: () => void;
}) {
  const navigate = useNavigate();
  const { choose, adding, refusal } = useAddTitle(pick, { onAdded: onLeave, onAsk });
  const held = libraryPath(pick);
  const year = pickYear(pick);
  const line = resultLine(pick);
  const handleClick = () => {
    if (held === null) {
      choose();
      return;
    }
    onLeave();
    void navigate(held);
  };
  return (
    <>
      <button
        type="button"
        autoFocus={focused}
        aria-disabled={adding}
        onClick={handleClick}
        onKeyDown={ignoreHeldEnter}
        className="flex min-h-16 w-full items-center gap-3.5 rounded-md px-2.5 py-2 text-left transition-colors outline-none hover:bg-sidebar-accent focus-visible:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-ring aria-disabled:cursor-default hover:[&_.text-link]:text-foreground focus-visible:[&_.text-link]:text-foreground hover:[&_.text-muted-foreground]:text-foreground focus-visible:[&_.text-muted-foreground]:text-foreground"
      >
        <RowThumb thumb={pickThumb(pick)} />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-body font-medium">
            {pickTitle(pick)}
            {year === null ? null : (
              <span className="font-normal text-muted-foreground"> · {year}</span>
            )}
          </span>
          {line === "" ? null : (
            <span className="line-clamp-2 text-small text-muted-foreground">{line}</span>
          )}
        </span>
        <AddWord pick={pick} adding={adding} />
      </button>
      {refusal === null ? null : (
        <p role="alert" className="px-2.5 pb-2 text-small text-status-failed">
          {refusal}
        </p>
      )}
    </>
  );
}
