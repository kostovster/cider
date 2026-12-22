import { useState } from "react";

import { cn } from "@/lib/utils";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLayout } from "@/hooks/useLayout";
import { QuestionsStep } from "@/components/blocks/add-title/questions";
import { SearchStep } from "@/components/blocks/add-title/search";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import type { AddPick, AddTitleKind, AddTitleModalState } from "@/store/add-title";

// MusicBrainz answers one request a second and a music search takes two.
const SEARCH_AFTER_MS: Readonly<Record<AddTitleKind, number>> = {
  movie: 300,
  series: 300,
  artist: 600,
};

const PHONE_SEARCH =
  "top-0 left-0 flex h-dvh max-h-none max-w-none translate-x-0 translate-y-0 flex-col rounded-none border-0 bg-background pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) sm:max-w-none";
const PHONE_QUESTIONS =
  "top-auto bottom-0 left-0 max-h-[92dvh] max-w-none translate-x-0 translate-y-0 overflow-y-auto rounded-none rounded-t-2xl border-x-0 border-b-0 pr-(--inset-right) pl-(--inset-left) data-[state=closed]:zoom-out-100 data-[state=open]:zoom-in-100 sm:max-w-none";

/**
 * Adds a title: a search for one of a kind, whose rows add at once, and what a title has to
 * be asked first. Opened on a pick it only asks.
 */
export function AddTitleModal({
  opening,
  onClose,
}: {
  opening: AddTitleModalState;
  onClose: () => void;
}) {
  const kind = opening.step === "add" ? opening.pick.kind : opening.kind;
  const phone = useLayout() === "phone";
  const [typed, setTyped] = useState(opening.step === "search" ? opening.query : "");
  const [entered, setEntered] = useState(typed.trim());
  const [asking, setAsking] = useState<AddPick | null>(null);
  const wanted = typed.trim();
  const settled = useDebouncedValue(wanted, SEARCH_AFTER_MS[kind]);
  const words = wanted === "" || wanted === entered ? wanted : settled;
  const pick = opening.step === "add" ? opening.pick : asking;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
    >
      <DialogContent
        showCloseButton={false}
        data-visual-scope
        className={cn(
          "gap-0 p-0",
          phone
            ? pick === null
              ? PHONE_SEARCH
              : PHONE_QUESTIONS
            : "top-30 left-content-center max-w-130 translate-y-0 sm:max-w-130",
        )}
      >
        {pick === null ? (
          <SearchStep
            kind={kind}
            phone={phone}
            typed={typed}
            words={words}
            onType={setTyped}
            onEnter={() => setEntered(wanted)}
            onAsk={setAsking}
            onLeave={onClose}
          />
        ) : (
          <>
            {phone ? (
              <div aria-hidden className="mx-auto mt-2 h-1 w-9 shrink-0 rounded-full bg-input" />
            ) : null}
            <QuestionsStep
              pick={pick}
              phone={phone}
              onBack={opening.step === "add" ? null : () => setAsking(null)}
              onLeave={onClose}
            />
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
