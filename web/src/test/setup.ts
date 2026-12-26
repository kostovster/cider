import "@testing-library/jest-dom/vitest";

import { afterAll, afterEach, beforeAll, vi } from "vitest";
import { cleanup, configure } from "@testing-library/react";

import { recordUnhandledRequest, server, takeUnhandledRequests } from "./server";

// Radix UI primitives (Select, etc.) call DOM APIs jsdom does not implement.
// Stub them so portal-based components can open under the test environment.
if (typeof Element.prototype.hasPointerCapture === "undefined") {
  Element.prototype.hasPointerCapture = () => false;
}
if (typeof Element.prototype.setPointerCapture === "undefined") {
  Element.prototype.setPointerCapture = () => undefined;
}
if (typeof Element.prototype.releasePointerCapture === "undefined") {
  Element.prototype.releasePointerCapture = () => undefined;
}
if (typeof Element.prototype.scrollIntoView === "undefined") {
  Element.prototype.scrollIntoView = () => undefined;
}
// jsdom has the function, which only reports that it is not implemented.
window.scrollTo = () => undefined;
if (typeof globalThis.ResizeObserver === "undefined") {
  globalThis.ResizeObserver = class {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  };
}

// jsdom does not implement matchMedia. The theme machinery (boot script, store
// slice, useTheme) resolves `system` through it, so theme tests need a stub.
// Default to light (matches: false); a test can install its own mock to
// simulate a dark OS or to assert listener subscription.
if (typeof window !== "undefined" && typeof window.matchMedia === "undefined") {
  window.matchMedia = (query) => {
    const list: Partial<MediaQueryList> = {
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    };
    return list as MediaQueryList;
  };
}

// jsdom has no idle callback, so a shell would fetch the other parts of the app 2 s into a test
// that never opens them. A test of that installs its own.
window.requestIdleCallback = () => 0;
window.cancelIdleCallback = () => undefined;

// On a loaded machine a starved worker misses Testing Library's 1 s default wait
// for UI that renders fine.
const ASYNC_UTIL_TIMEOUT_MS = 3000;
configure({ asyncUtilTimeout: ASYNC_UTIL_TIMEOUT_MS });

// sonner's TIME_BEFORE_UNMOUNT (200 ms) plus 1 ms: a timer this long fires after every removal scheduled before it.
const TOAST_REMOVAL_BOUND_MS = 201;

type TeardownStep = () => void;

function failOnUnhandledRequests(): void {
  const unhandled = takeUnhandledRequests();
  if (unhandled.length > 0) {
    throw new Error(
      `Unhandled request(s) with no MSW handler; stub them with server.use(...):\n  ${unhandled.join("\n  ")}`,
    );
  }
}

const TEARDOWN_STEPS: readonly TeardownStep[] = [
  cleanup,
  () => server.resetHandlers(),
  () => localStorage.clear(),
  () => vi.useRealTimers(),
  failOnUnhandledRequests,
];

async function tearDownTest(): Promise<void> {
  const outcomes = await Promise.allSettled(TEARDOWN_STEPS.map(async (step) => step()));
  const failures: unknown[] = outcomes.flatMap((outcome) =>
    outcome.status === "rejected" ? [outcome.reason as unknown] : [],
  );
  if (failures.length > 0) {
    throw new AggregateError(failures, "the test teardown failed");
  }
}

function waitForToastRemovals(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, TOAST_REMOVAL_BOUND_MS));
}

beforeAll(() => server.listen({ onUnhandledRequest: recordUnhandledRequest }));
afterEach(tearDownTest);
afterAll(async () => {
  // A toast removal outlives its unmounted tree and must not fire after this file's environment is torn down.
  await waitForToastRemovals();
  server.close();
  failOnUnhandledRequests();
});
