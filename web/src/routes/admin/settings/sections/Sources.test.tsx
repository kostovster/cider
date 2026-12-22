import { beforeEach, describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";

import type { IndexerView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { NO_INDEXER_USE } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { SECTION_ANCHORS } from "@/routes/admin/settings/sections";
import { Sources } from "@/routes/admin/settings/sections/Sources";

const INDEXER: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["2000"],
  created_at: 1_700_000_000,
  enabled: true,
  has_secret: false,
  id: 1,
  kind: "newznab",
  name: "My Indexer",
  priority: 1,
  url: "https://nzb.example",
  health: "healthy",
};

describe("Sources section", () => {
  beforeEach(() => {
    stubDesktop();
    server.use(http.get("/api/download-clients", () => HttpResponse.json([])));
  });

  it("renders each Sources anchor as a named group holding its settings", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));

    renderWithProviders(<Sources />);

    const groups = [
      ["indexers", /^Indexers/],
      ["soulseek", /^Soulseek$/],
    ] as const;
    expect(groups.map(([anchor]) => anchor)).toEqual(SECTION_ANCHORS.sources);
    for (const [anchor, name] of groups) {
      expect(screen.getByRole("region", { name })).toHaveAttribute("id", anchor);
    }

    const indexers = screen.getByRole("region", { name: /^Indexers/ });
    expect(await within(indexers).findByText("My Indexer")).toBeInTheDocument();
  });

  it("does not surface notifications and never queries the webhook route", async () => {
    let webhookCalled = false;
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
      http.get("/api/webhooks", () => {
        webhookCalled = true;
        return HttpResponse.json([]);
      }),
    );

    renderWithProviders(<Sources />);
    await screen.findByText("My Indexer");

    expect(screen.queryByText("Notifications")).not.toBeInTheDocument();
    expect(webhookCalled).toBe(false);
  });
});
