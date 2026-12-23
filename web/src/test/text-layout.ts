import { act } from "@testing-library/react";
import { onTestFinished, vi } from "vitest";

const LINE_HEIGHT = 20;
const CHARACTER_WIDTH = 10;

// Lays every element's text out as a browser would, which jsdom does not: characters 10 px wide on lines of 20 px, wrapped at `width`, until the test ends.
export function layOutText(width: number): { resize: (width: number) => void } {
  let current = width;
  const observers = new Set<() => void>();

  const style = document.createElement("style");
  style.textContent = `* { line-height: ${LINE_HEIGHT}px }`;
  document.head.append(style);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      readonly #tell: () => void;
      constructor(tell: () => void) {
        this.#tell = tell;
      }
      observe(): void {
        observers.add(this.#tell);
      }
      unobserve(): void {
        observers.delete(this.#tell);
      }
      disconnect(): void {
        observers.delete(this.#tell);
      }
    },
  );
  const rect = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      const lines = Math.ceil(((this.textContent ?? "").length * CHARACTER_WIDTH) / current);
      return new DOMRect(0, 0, current, lines * LINE_HEIGHT);
    });
  onTestFinished(() => {
    style.remove();
    rect.mockRestore();
    vi.unstubAllGlobals();
  });
  return {
    resize: (next) => {
      current = next;
      act(() => observers.forEach((tell) => tell()));
    },
  };
}
