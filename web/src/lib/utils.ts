import { clsx, type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

// The type-scale steps of globals.css (`--text-<step>` in @theme). tailwind-merge only knows
// Tailwind's own sizes, so it would read `text-<step>` as a colour and drop it beside one.
const TYPE_SCALE = ["caption", "small", "body", "body-m", "subsection", "section", "page-title"];

const twMerge = extendTailwindMerge({
  extend: { classGroups: { "font-size": [{ text: TYPE_SCALE }] } },
});

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

/**
 * The exhaustive `switch` default: `value` must have narrowed to `never`, so a new variant
 * fails the type check at the call; a value that arrives anyway throws an `Error` with `message`.
 */
export function unreachable(_value: never, message: string): never {
  throw new Error(message);
}
