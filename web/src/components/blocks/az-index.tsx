import type { PointerEvent, ReactNode } from "react";

import { INDEX_LETTERS, type IndexLetter } from "@/lib/letters";

const LETTER_HEIGHT_PX = 16;

function nearestPresent(
  letter: IndexLetter,
  present: ReadonlySet<IndexLetter>,
): IndexLetter | undefined {
  const at = INDEX_LETTERS.indexOf(letter);
  return (
    INDEX_LETTERS.slice(at).find((l) => present.has(l)) ??
    INDEX_LETTERS.slice(0, at)
      .reverse()
      .find((l) => present.has(l))
  );
}

function letterAt(event: PointerEvent<HTMLElement>): IndexLetter {
  const top = event.currentTarget.getBoundingClientRect().top;
  const index = Math.floor((event.clientY - top) / LETTER_HEIGHT_PX);
  const letter = INDEX_LETTERS[Math.min(Math.max(index, 0), INDEX_LETTERS.length - 1)];
  if (letter === undefined) {
    throw new Error(`no index letter at ${index}`);
  }
  return letter;
}

/**
 * The phone list's A–Z scrub strip, 20×432 at every text size: clicking a letter, or pressing and dragging
 * along the strip, selects the letter under the pointer, or the nearest letter after it
 * that has a section (else before it). It is the one control below 44 px.
 */
export function AzIndex({
  present,
  onSelect,
}: {
  present: ReadonlySet<IndexLetter>;
  onSelect: (letter: IndexLetter) => void;
}) {
  const handleLetter = (letter: IndexLetter) => {
    const target = nearestPresent(letter, present);
    if (target !== undefined) {
      onSelect(target);
    }
  };
  const handlePointerDown = (event: PointerEvent<HTMLElement>) => {
    // A mouse clicks the letters; a finger presses and drags along the strip.
    if (event.pointerType !== "mouse") {
      event.currentTarget.setPointerCapture(event.pointerId);
      handleLetter(letterAt(event));
    }
  };
  const handlePointerMove = (event: PointerEvent<HTMLElement>) => {
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      handleLetter(letterAt(event));
    }
  };

  return (
    <nav
      aria-label="Jump to letter"
      data-visual-exempt
      className="flex w-[20px] touch-none flex-col items-center select-none"
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
    >
      {INDEX_LETTERS.map((letter) => (
        <button
          key={letter}
          type="button"
          tabIndex={-1}
          aria-label={letter === "#" ? "Numbers and symbols" : letter}
          onClick={() => handleLetter(letter)}
          className="h-[16px] w-[20px] text-[12px] leading-[16px] font-semibold text-link"
        >
          {letter}
        </button>
      ))}
    </nav>
  );
}

function sectionId(label: string, letter: IndexLetter): string {
  return `${label}-${letter === "#" ? "num" : letter}`.toLowerCase();
}

/**
 * A phone list in letter sections: each letter's header sticks to the top while its
 * rows scroll, and the A–Z strip rides the right edge.
 */
export function LetterSections<T>({
  label,
  groups,
  renderRow,
}: {
  label: string;
  groups: readonly { letter: IndexLetter; items: readonly T[] }[];
  renderRow: (item: T) => ReactNode;
}) {
  const present = new Set(groups.map((g) => g.letter));
  return (
    <div
      aria-label={label}
      role="region"
      className="relative -mx-[16px] [&>section:last-child>ul>li:last-child]:border-b-0"
    >
      <div className="absolute top-8 right-1 bottom-0 z-10">
        <div className="sticky top-2">
          <AzIndex
            present={present}
            onSelect={(letter) =>
              document.getElementById(sectionId(label, letter))?.scrollIntoView({ block: "start" })
            }
          />
        </div>
      </div>
      {groups.map(({ letter, items }) => (
        <section key={letter}>
          <h2
            id={sectionId(label, letter)}
            className="sticky top-0 z-1 h-7 bg-background px-4 py-1 text-small font-semibold text-muted-foreground"
          >
            {letter}
          </h2>
          <ul>{items.map(renderRow)}</ul>
        </section>
      ))}
    </div>
  );
}
