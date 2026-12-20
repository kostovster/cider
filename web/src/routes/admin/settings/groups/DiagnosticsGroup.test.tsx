import { describe, expect, it } from "vitest";
import { act, screen } from "@testing-library/react";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { DiagnosticsGroup } from "@/routes/admin/settings/groups/DiagnosticsGroup";
import { apiError } from "@/test/fixtures";

function serveStatus(pepper: { present: boolean; source: string }): void {
  server.use(http.get("/api/security-status", () => HttpResponse.json({ api_key_pepper: pepper })));
}

describe("Diagnostics group", () => {
  it.each([
    ["loaded", "Loaded from disk"],
    ["generated", "Created on first start"],
  ])("describes a %s signing secret in plain words from lg", async (source, copy) => {
    stubDesktop();
    serveStatus({ present: true, source });
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByText(copy)).toBeInTheDocument();
    expect(screen.getByText("API-key signing secret")).toBeInTheDocument();
    expect(screen.getByText("Signs API keys. Never shown.")).toBeInTheDocument();
  });

  it.each([
    ["loaded", "Loaded"],
    ["generated", "Created"],
  ])("says a %s signing secret in one word below lg", async (source, word) => {
    serveStatus({ present: true, source });
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByText(word)).toBeInTheDocument();
    expect(screen.getByText("Signing secret")).toBeInTheDocument();
    expect(screen.getByText("Never shown")).toBeInTheDocument();
  });

  it("shows a source it has no wording for verbatim", async () => {
    serveStatus({ present: true, source: "constructor" });
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByText("constructor")).toBeInTheDocument();
  });

  it("shows a loading chip until the status arrives", async () => {
    let release!: () => void;
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/security-status", async () => {
        await released;
        return HttpResponse.json({ api_key_pepper: { present: true, source: "loaded" } });
      }),
    );
    stubDesktop();
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByLabelText("Loading")).toBeInTheDocument();

    await act(async () => {
      release();
    });
    expect(await screen.findByText("Loaded from disk")).toBeInTheDocument();
    expect(screen.queryByLabelText("Loading")).not.toBeInTheDocument();
  });

  it("flags a missing signing secret", async () => {
    serveStatus({ present: false, source: "generated" });
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByText("Not set")).toBeInTheDocument();
  });

  it("shows a status it cannot read on the row, in place of its line", async () => {
    server.use(
      http.get("/api/security-status", () => apiError(500, "internal", "database is locked")),
    );
    renderWithProviders(<DiagnosticsGroup />);

    expect(await screen.findByRole("alert")).toHaveTextContent("database is locked");
    expect(screen.queryByText("Never shown")).not.toBeInTheDocument();
  });
});
