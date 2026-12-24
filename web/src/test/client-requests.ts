import { http, HttpResponse } from "msw";
import { expect, vi } from "vitest";

import { server } from "@/test/server";

/** The caller's abort signal, handed to every read of a request table. */
export const { signal } = new AbortController();

/**
 * Stands for the body of any method that takes one: the clients send it on unread, so what goes
 * out is `ANY_BODY_SENT`.
 */
export const ANY_BODY = { any: "body" } as never;
export const ANY_BODY_SENT = '{"any":"body"}';

/** One client call, and the method, address and body it sends, written as one line. */
export type ClientRequest = readonly [send: () => Promise<unknown>, line: string];

/** Makes the call and checks everything it hands to `fetch`; a read passes `signal` on. */
export async function expectRequest([send, line]: ClientRequest): Promise<void> {
  server.use(http.all("*", () => new HttpResponse(null, { status: 204 })));
  vi.spyOn(document, "cookie", "get").mockReturnValue("cider_csrf=csrf-token");
  const fetched = vi.spyOn(globalThis, "fetch");

  await send();

  // The clients hand `fetch` an address and a body that are strings already.
  const calls = fetched.mock.calls as [string, (RequestInit & { body?: string })?][];
  const requests = calls.map(([url, init]) => {
    const { method, body, signal: sentSignal, ...rest } = init ?? {};
    const address = url.replace(window.location.origin, "");
    return {
      line: [method, address, ...(body === undefined ? [] : [body])].join(" "),
      passesSignal: sentSignal === signal,
      ...rest,
    };
  });
  const read = line.startsWith("GET ");
  expect(requests).toEqual([
    {
      line,
      passesSignal: read,
      credentials: "include",
      headers: {
        ...(read ? {} : { "X-CSRF-Token": "csrf-token" }),
        ...(line.endsWith("}") ? { "Content-Type": "application/json" } : {}),
      },
    },
  ]);
}
