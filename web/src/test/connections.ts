import { http, HttpResponse } from "msw";

import { server } from "@/test/server";

/** Every Test of a new connection and of a stored one passes, which adding one asks for. */
export function servePassingTests(list: "indexers" | "download-clients"): void {
  const passed = () => HttpResponse.json({ status: "healthy" });
  server.use(http.post(`/api/${list}/test`, passed), http.post(`/api/${list}/:id/test`, passed));
}
