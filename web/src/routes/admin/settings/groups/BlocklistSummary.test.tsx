import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import { http, HttpResponse } from "msw";

import type { BlocklistEntryView } from "@/lib/api";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { makeBlocklistMockup } from "@/test/settings";
import { BlocklistSummary } from "@/routes/admin/settings/groups/BlocklistSummary";
import { apiError } from "@/test/fixtures";

function serve(entries: BlocklistEntryView[]) {
  server.use(http.get("/api/blocklist", () => HttpResponse.json(entries)));
}

describe("BlocklistSummary", () => {
  it("says how many releases are blocked and what happens to them, opening the blocklist", async () => {
    stubDesktop();
    serve(makeBlocklistMockup(new Date()));

    renderWithProviders(<BlocklistSummary />);

    const link = await screen.findByRole("link", { name: /^193 blocked releases/ });
    expect(link).toHaveAttribute("href", "/admin/settings/blocklist");
    expect(link).toHaveTextContent(
      "177 expire on their own within 14 days · 16 stay until you unblock them",
    );
    expect(link).toHaveTextContent(/Open$/);
    expect(link).not.toHaveTextContent("Open blocklist");
  });

  it("says the phone's shorter line", async () => {
    serve(makeBlocklistMockup(new Date()));

    renderWithProviders(<BlocklistSummary />);

    const link = await screen.findByRole("link", { name: /^193 blocked releases/ });
    expect(link).toHaveTextContent("177 expire within 14 days");
    expect(link).not.toHaveTextContent("stay until");
  });

  it("names an empty blocklist, and one where everything stays", async () => {
    stubDesktop();
    const [kept] = makeBlocklistMockup(new Date()).filter((entry) => entry.kind === "permanent");
    serve(kept === undefined ? [] : [kept]);

    renderWithProviders(<BlocklistSummary />);

    expect(
      await screen.findByRole("link", { name: /^1 blocked release 1 stay until you unblock them/ }),
    ).toBeInTheDocument();
  });

  it("shows a failed read with Retry", async () => {
    server.use(http.get("/api/blocklist", () => apiError(500, "internal", "db")));

    renderWithProviders(<BlocklistSummary />);

    expect(await screen.findByText("Couldn't load the blocklist")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /retry/i })).toBeInTheDocument();
  });
});
