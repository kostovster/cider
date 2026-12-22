import { describe, expect, it } from "vitest";

import type { RequestView } from "@/lib/requestApi";
import { requestPlace, type RequestPlace } from "@/lib/requestPlace";
import { makeEpisodesReady } from "@/test/fixtures";

type Progress = Exclude<RequestView["progress"], undefined>;

const episodes = (ready: number, aired: number): Progress => ({
  kind: "episodes",
  ...makeEpisodesReady(ready, aired),
  download_progress: null,
});

describe("requestPlace", () => {
  it.each<[RequestPlace, RequestView["status"], Progress]>([
    ["on_the_way", "pending", null],
    ["on_the_way", "approved", null],
    ["on_the_way", "approved", episodes(8, 9)],
    ["in_library", "completed", { kind: "available", since: "2026-12-02T10:00:00Z" }],
    ["in_library", "completed", episodes(1, 7)],
    ["in_library", "completed", null],
    ["on_the_way", "completed", episodes(0, 7)],
    ["on_the_way", "completed", { kind: "downloading", progress: 0.5 }],
    ["earlier", "completed", { kind: "gone" }],
    ["declined", "declined", null],
  ])("stands %s: %s with %o", (place, status, progress) => {
    expect(requestPlace({ status, progress })).toBe(place);
  });
});
