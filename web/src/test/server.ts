import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";

// Default handlers: `/ready` answers a new boot id on every call, so a save that
// waits for cider to restart sees it back at its first poll; Home's calendar reads
// answer nothing coming and no feed link, since every screen under the setup gate
// renders Home; a title on disk opens in no Plex, since every title page asks. Every
// other request needs the test's own `server.use(...)`.
export const server = setupServer(
  http.get("/ready", () => HttpResponse.json({ status: "ready", boot_id: crypto.randomUUID() })),
  http.get("/api/calendar", () => HttpResponse.json([])),
  http.get("/api/calendar/tokens", () => HttpResponse.json([])),
  http.get("/api/:titles/:id/plex-link", () => HttpResponse.json({ kind: "not_connected" })),
  http.get("/api/request/browse/:titles/:id/plex-link", () =>
    HttpResponse.json({ kind: "not_connected" }),
  ),
);

/** `/ready` answers each boot id or failing status in turn, then the last one for good. */
export function readyAnswering(...answers: (string | number)[]): void {
  let call = 0;
  server.use(
    http.get("/ready", () => {
      const answer = answers[Math.min(call, answers.length - 1)];
      call += 1;
      return typeof answer === "number"
        ? new HttpResponse(null, { status: answer })
        : HttpResponse.json({ status: "ready", boot_id: answer });
    }),
  );
}

/** `/ready` answers the boot before the save, then refuses until `back()` is called. */
export function holdRestart(): { back: () => void } {
  let returned = false;
  let calls = 0;
  server.use(
    http.get("/ready", () => {
      calls += 1;
      if (calls === 1) {
        return HttpResponse.json({ status: "ready", boot_id: "before" });
      }
      return returned
        ? HttpResponse.json({ status: "ready", boot_id: "after" })
        : new HttpResponse(null, { status: 502 });
    }),
  );
  return {
    back: () => {
      returned = true;
    },
  };
}

/** Answers each `GET path` with `body`, or what the resolver returns; returns each load's query. */
export function serveList(path: string, body: readonly object[] | (() => Response)): string[] {
  const loads: string[] = [];
  server.use(
    http.get(path, ({ request }) => {
      loads.push(new URL(request.url).search);
      return typeof body === "function" ? body() : HttpResponse.json(body);
    }),
  );
  return loads;
}

const unhandledRequests: string[] = [];

/**
 * `onUnhandledRequest` callback: records the request (method and path only,
 * never the query or body) and fails it, so it never reaches the real network.
 * MSW's built-in "error" strategy only prints and leaves the test green;
 * `setup.ts` fails the test from what this records.
 */
export function recordUnhandledRequest(request: Request): never {
  const path = new URL(request.url).pathname;
  unhandledRequests.push(`${request.method} ${path}`);
  // MSW errors an HTTP request on a thrown network-error Response, but a
  // WebSocket connection only on a thrown Error.
  if (request.headers.get("upgrade") === "websocket") {
    throw new Error(`Unhandled WebSocket connection to ${path}`);
  }
  throw HttpResponse.error();
}

/** Returns the requests recorded since the last call, and clears them. */
export function takeUnhandledRequests(): string[] {
  return unhandledRequests.splice(0);
}
