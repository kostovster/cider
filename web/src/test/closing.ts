import { vi } from "vitest";

/**
 * Keeps every dialog and sheet that closes on the page, as its closing animation does in a
 * browser: jsdom runs none, so they would be gone at once. Lasts until the mocks are restored.
 */
export function holdClosing(): void {
  const computed = window.getComputedStyle.bind(window);
  vi.spyOn(window, "getComputedStyle").mockImplementation((element, pseudo) => {
    const style = computed(element, pseudo);
    Object.defineProperty(style, "animationName", {
      get: () => (element.getAttribute("data-state") === "closed" ? "exit" : "none"),
    });
    return style;
  });
}
