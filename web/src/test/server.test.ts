import { describe, expect, it } from "vitest";
import { http, HttpResponse } from "msw";

import { server, takeUnhandledRequests } from "@/test/server";

function localUrl(path: string): URL {
  return new URL(path, window.location.origin);
}

describe("unhandled request recorder", () => {
  it("fails an unhandled request as a network error and records its method and path", async () => {
    await expect(fetch(localUrl("/api/never-stubbed?token=secret"))).rejects.toThrow(TypeError);
    await expect(
      fetch(localUrl("/api/never-stubbed"), {
        method: "POST",
        body: "payload",
      }),
    ).rejects.toThrow(TypeError);

    // Draining here keeps the setup-level afterEach from failing this test.
    expect(takeUnhandledRequests()).toEqual(["GET /api/never-stubbed", "POST /api/never-stubbed"]);
    expect(takeUnhandledRequests()).toEqual([]);
  });

  it("errors an unhandled WebSocket connection and records it", async () => {
    const socket = new WebSocket(localUrl("/ws-never-stubbed").href.replace(/^http/, "ws"));

    await new Promise<void>((resolve) => {
      socket.addEventListener("error", () => resolve(), { once: true });
    });

    expect(takeUnhandledRequests()).toEqual(["GET /ws-never-stubbed"]);
  });

  it("records nothing for a request a handler answers", async () => {
    server.use(http.get("/api/stubbed", () => HttpResponse.json({ ok: true })));

    const res = await fetch(localUrl("/api/stubbed"));

    expect(await res.json()).toEqual({ ok: true });
    expect(takeUnhandledRequests()).toEqual([]);
  });
});
