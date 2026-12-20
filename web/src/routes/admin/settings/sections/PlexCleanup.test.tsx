import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { stubDesktop } from "@/test/music";
import { mediaServerHandlers, PLEX_MOCKUP } from "@/test/quality-servers";
import { holdRestart, server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { SECTION_ANCHORS } from "@/routes/admin/settings/sections";
import { PlexCleanup } from "@/routes/admin/settings/sections/PlexCleanup";
import { apiError } from "@/test/fixtures";

function renderSection(at = "/admin/settings/plex") {
  return renderWithProviders(
    <>
      <PlexCleanup />
      <Toaster />
    </>,
    [at],
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Media servers section", () => {
  it("holds Plex and Jellyfin as rows of one card, then the metadata sources, under their anchors", async () => {
    stubDesktop();
    server.use(...mediaServerHandlers());

    renderSection();

    const groups = [
      ["plex-server", "Plex"],
      ["jellyfin-server", "Jellyfin"],
      ["metadata", "Metadata"],
    ] as const;
    expect(groups.map(([anchor]) => anchor)).toEqual(SECTION_ANCHORS.plex);
    for (const [anchor, name] of groups) {
      expect(await screen.findByRole("region", { name })).toHaveAttribute("id", anchor);
    }
    const plex = screen.getByRole("region", { name: "Plex" });
    const jellyfin = screen.getByRole("region", { name: "Jellyfin" });
    expect(plex.closest("form")?.parentElement).toBe(jellyfin.closest("form")?.parentElement);
    expect(await within(plex).findByText("Connected")).toBeInTheDocument();
    await waitFor(() =>
      expect(within(plex).getByText("192.0.2.10:32400").parentElement).toHaveTextContent(
        "192.0.2.10:32400 · Movies, TV Shows, Music",
      ),
    );
    expect(within(plex).queryByRole("textbox", { name: "Server" })).toBeNull();
    expect(within(jellyfin).getByText("Not connected")).toBeInTheDocument();
    expect(within(jellyfin).getByRole("button", { name: "Connect Jellyfin" })).toBeInTheDocument();

    const metadata = screen.getByRole("region", { name: "Metadata" });
    expect(
      within(metadata).getByText("Where titles, dates and artwork come from."),
    ).toBeInTheDocument();
    expect(await within(metadata).findAllByText("Healthy")).toHaveLength(2);
    expect(
      within(metadata).getByText("Movies and series · key saved · region United States"),
    ).toBeInTheDocument();
    expect(
      within(metadata)
        .getAllByRole("button", { name: /^Edit / })
        .map((edit) => edit.getAttribute("aria-label")),
    ).toEqual(["Edit TMDB", "Edit MusicBrainz"]);
    expect(screen.queryByRole("region", { name: "Watched-media cleanup" })).not.toBeInTheDocument();
  });

  it("opens Plex's fields in place with Test and its verdict inside the pane", async () => {
    stubDesktop();
    const user = userEvent.setup();
    server.use(...mediaServerHandlers());
    renderSection();
    const plex = await screen.findByRole("region", { name: "Plex" });

    await user.click(await within(plex).findByRole("button", { name: "Edit Plex" }));

    expect(within(plex).getByRole("textbox", { name: "Server" })).toHaveValue(
      "http://192.0.2.10:32400",
    );
    expect(within(plex).getByText("Saved")).toBeInTheDocument();
    await user.click(within(plex).getByRole("button", { name: "Test" }));
    expect(await within(plex).findByText("· 3 libraries")).toBeInTheDocument();
  });

  it("asks before a dirty pane's Close drops the edit", async () => {
    stubDesktop();
    const user = userEvent.setup();
    server.use(...mediaServerHandlers());
    renderSection();
    const plex = await screen.findByRole("region", { name: "Plex" });
    await user.click(await within(plex).findByRole("button", { name: "Edit Plex" }));
    await user.type(within(plex).getByRole("textbox", { name: "Server" }), "/x");

    await user.click(within(plex).getByRole("button", { name: "Close Plex" }));
    const confirm = within(await screen.findByRole("dialog", { name: "Discard changes?" }));
    await user.click(confirm.getByRole("button", { name: "Discard" }));

    await waitFor(() => expect(within(plex).queryByRole("textbox", { name: "Server" })).toBeNull());
    expect(screen.queryByRole("button", { name: "Save and restart" })).toBeNull();
  });

  it.each([
    ["from lg", stubDesktop],
    ["on the phone", () => undefined],
  ])("opens the pane a link names, %s", async (_layout, stub) => {
    stub();
    server.use(...mediaServerHandlers());

    renderSection("/admin/settings/plex#jellyfin-server");

    const jellyfin = await screen.findByRole("region", { name: "Jellyfin" });
    expect(await within(jellyfin).findByRole("textbox", { name: "Server" })).toBeInTheDocument();
    const plex = screen.getByRole("region", { name: "Plex" });
    expect(within(plex).queryByRole("textbox", { name: "Server" })).toBeNull();
  });

  it("opens both metadata sources on a link to #metadata", async () => {
    stubDesktop();
    server.use(...mediaServerHandlers());

    renderSection("/admin/settings/plex#metadata");

    expect(await screen.findByLabelText("TMDB API key")).toBeInTheDocument();
    expect(screen.getByLabelText("Contact email")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Test TMDB" })).toBeInTheDocument();
  });

  it("on the phone a row opens the same pane under it", async () => {
    const user = userEvent.setup();
    server.use(...mediaServerHandlers());
    renderSection();

    const row = await screen.findByRole("button", { name: /^Plex/ });
    await waitFor(() => expect(row).toHaveTextContent("Connected · 192.0.2.10"));
    await user.click(row);

    const plex = screen.getByRole("region", { name: "Plex" });
    expect(within(plex).getByRole("textbox", { name: "Server" })).toBeInTheDocument();
    expect(row).toHaveAttribute("aria-expanded", "true");
  });

  it("shows the restart banner and locks the page from the accepted save until cider is back, then closes the pane", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const restart = holdRestart();
    server.use(
      ...mediaServerHandlers(),
      http.put("/api/plex-settings", () => HttpResponse.json(PLEX_MOCKUP)),
    );
    renderSection();
    const plex = await screen.findByRole("region", { name: "Plex" });
    await user.click(await within(plex).findByRole("button", { name: "Edit Plex" }));

    await user.type(within(plex).getByRole("textbox", { name: "Server" }), "/x");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByText("Saved. Restarting cider…")).toBeInTheDocument();
    expect(screen.getByText(/^Reconnecting · \d+ s$/)).toBeInTheDocument();
    const page = screen.getByRole("region", { name: "Metadata" }).parentElement as HTMLElement;
    expect(page).toHaveAttribute("inert");
    expect(page).toHaveClass("opacity-50");

    restart.back();
    expect(await screen.findByText("cider is back")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByText("Saved. Restarting cider…")).toBeNull());
    expect(page).not.toHaveAttribute("inert");
    expect(within(plex).queryByRole("textbox", { name: "Server" })).toBeNull();
  });

  it("shows no banner when the save is refused; the error stays in the open pane", async () => {
    stubDesktop();
    const user = userEvent.setup();
    server.use(
      ...mediaServerHandlers(),
      http.put("/api/plex-settings", () => apiError(400, "bad_request", "Plex is unreachable")),
    );
    renderSection();
    const plex = await screen.findByRole("region", { name: "Plex" });
    await user.click(await within(plex).findByRole("button", { name: "Edit Plex" }));

    await user.type(within(plex).getByRole("textbox", { name: "Server" }), "/x");
    await user.click(screen.getByRole("button", { name: "Save and restart" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Plex is unreachable");
    expect(screen.queryByText("Saved. Restarting cider…")).toBeNull();
    expect(within(plex).getByRole("textbox", { name: "Server" })).toBeInTheDocument();
  });
});
