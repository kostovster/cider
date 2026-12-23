import { useLayoutEffect, useRef, useState } from "react";

import { cn } from "@/lib/utils";
import { useOpenParts } from "@/hooks/useOpenParts";

const SHOWN_LINES = 3;
const PART = "about";

function isLong(text: HTMLElement): boolean {
  const lines = text.getBoundingClientRect().height / parseFloat(getComputedStyle(text).lineHeight);
  return Math.round(lines) > SHOWN_LINES;
}

function useIsLong(text: string) {
  const ref = useRef<HTMLSpanElement>(null);
  const [long, setLong] = useState(false);
  useLayoutEffect(() => {
    const element = ref.current;
    const paragraph = element?.parentElement;
    if (!element || !paragraph) {
      return;
    }
    const measure = () => setLong(isLong(element));
    measure();
    // Never cut itself, the paragraph changes its size with the width, the text size and the font.
    const observer = new ResizeObserver(measure);
    observer.observe(paragraph);
    return () => observer.disconnect();
  }, [text]);
  return { ref, long };
}

/**
 * What a title is about: three lines, with More only where the text is longer. The address
 * names an opened text, so it is open when the page is gone back to. `source` names the page
 * the text comes from, always in view.
 */
export function TitleDescription({
  text,
  source,
}: {
  text: string;
  source?: { name: string; url: string } | undefined;
}) {
  const { isOpen, setOpen } = useOpenParts();
  const { ref, long } = useIsLong(text);
  const open = isOpen(PART);
  const word = open ? "Less" : "More";
  return (
    <section aria-label="About" className="max-w-180">
      <div className="relative">
        <div className={cn(!open && "max-h-[3lh] overflow-clip", "text-body")}>
          <p className="whitespace-pre-line">
            <span ref={ref}>{text}</span>
            {open && long ? (
              // Keeps the last line clear of the word that lies over its end.
              <span aria-hidden className="invisible font-medium">{`  ${word}`}</span>
            ) : null}
          </p>
        </div>
        {long ? (
          <div
            className={cn(
              "pointer-events-none absolute right-0 bottom-0 flex",
              !open && "bg-linear-to-r from-transparent to-background to-[2.5rem] pl-12",
            )}
          >
            {/* The word alone takes a tap, so the text can be selected; the phone's 44 px reach
                up and to the left, clear of the source under it. */}
            <button
              type="button"
              aria-expanded={open}
              onClick={() => setOpen(PART, !open)}
              className="pointer-events-auto relative rounded-sm text-body font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none max-lg:after:absolute max-lg:after:-top-[24px] max-lg:after:right-0 max-lg:after:bottom-0 max-lg:after:-left-[16px]"
            >
              {word}
            </button>
          </div>
        ) : null}
      </div>
      {source ? (
        <p className="mt-1 text-small text-muted-foreground">
          From{" "}
          <a
            href={source.url}
            target="_blank"
            rel="noreferrer"
            className="relative font-medium text-link after:absolute after:-inset-x-2 after:-top-1 after:-bottom-5"
          >
            {source.name}
          </a>
        </p>
      ) : null}
    </section>
  );
}
