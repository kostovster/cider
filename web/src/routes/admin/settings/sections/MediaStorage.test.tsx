import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { SECTION_ANCHORS } from "@/lib/settingsSections";
import { libraryHandlers, makeLibraryMockup } from "@/test/library";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { MediaStorage } from "@/routes/admin/settings/sections/MediaStorage";

const NOW = new Date(2026, 10, 13, 18, 0);

// A row's text: its title line, then its facts line.
function rowText(element: HTMLElement): string {
  return (element.closest("[data-slot=settings-row]") as HTMLElement).textContent;
}

describe("Library section from lg", () => {
  beforeEach(() => {
    stubDesktop();
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
    server.use(...libraryHandlers(makeLibraryMockup(NOW)));
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("puts root folders, the scan, the subtitles and cleanup first and Advanced at the foot, with no index", async () => {
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);

    const groups = [
      ["root-folders", /^Root folders/],
      ["library-scan", /^Library scan$/],
      ["subtitles", /^Subtitles$/],
      ["cleanup", /^Watched-media cleanup$/],
      ["browse-roots", /^Advanced$/],
    ] as const;
    expect(groups.map(([anchor]) => anchor).sort()).toEqual([...SECTION_ANCHORS.library].sort());
    const regions = groups.map(([, name]) => screen.getByRole("region", { name }));
    expect(regions.map((region) => region.id)).toEqual(groups.map(([anchor]) => anchor));
    expect(await within(regions[0]!).findByText("/library/movies")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Library groups" })).toBeNull();
  });

  it("shows each root's path, chip and facts, and only a copying root says so, with Accept copies", async () => {
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);
    const roots = screen.getByRole("region", { name: /^Root folders/ });

    expect(rowText(await within(roots).findByText("/library/movies"))).toBe(
      "/library/moviesHardlinks Movies · 23 movies · 76.0 GB · 11.3 TB free",
    );
    expect(within(roots).getByText("Checked 9 Nov")).toBeInTheDocument();
    expect(within(roots).queryByText("qBittorrent")).toBeNull();
    expect(
      within(roots).getByText(
        "qBittorrent and slskd download to another filesystem, so each import here is a full copy.",
      ),
    ).toBeInTheDocument();
    expect(within(roots).getAllByRole("button", { name: "Accept copies" })).toHaveLength(1);
  });

  it("draws the last scan as one row of its non-zero counts, and the review waiting with Review N", async () => {
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);
    const scan = screen.getByRole("region", { name: /^Library scan$/ });

    expect(
      await within(scan).findByText(
        "Adds what is already in your folders. Where it finds two copies of the same track, movie or episode, it keeps the better one and deletes the other for good.",
      ),
    ).toBeInTheDocument();
    expect(rowText(await within(scan).findByText("Last scan Mon 2 Nov, 17:47"))).toBe(
      "Last scan Mon 2 Nov, 17:47Completed 2,242 seen · 17 sent to review · took 1 min 28 s",
    );
    expect(rowText(await within(scan).findByText("5 folders wait for review"))).toContain(
      "Mushroom Jazz, Home, Liquid Spirit and 2 more",
    );
    expect(within(scan).getByRole("link", { name: "Review 5" })).toHaveAttribute(
      "href",
      "/admin/library/review",
    );
    expect(within(scan).queryByText("Adopted")).toBeNull();
    expect(within(scan).getByRole("button", { name: "Scan again" })).toBeInTheDocument();
  });

  it("sums the cleanup up in four lines; Edit opens its form and Run report now in place", async () => {
    const user = userEvent.setup();
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);
    const cleanup = screen.getByRole("region", { name: /^Watched-media cleanup$/ });

    await waitFor(() =>
      expect(within(cleanup).getByText("Mode").parentElement).toHaveTextContent(
        "ModeDelete watched",
      ),
    );
    expect(within(cleanup).getByText("Runs").parentElement).toHaveTextContent(
      "RunsDaily at 05:00 · 48 h after the last watch",
    );
    expect(within(cleanup).getByText("Counts").parentElement).toHaveTextContent(
      "Counts3 of alex, jo, kim, owner and Robin must have watched",
    );
    expect(within(cleanup).getByText("Last run").parentElement).toHaveTextContent(
      "Last runToday 05:00 · deleted nothing",
    );
    expect(within(cleanup).queryByRole("button", { name: "Run report now" })).toBeNull();

    await user.click(within(cleanup).getByRole("button", { name: "Edit cleanup" }));

    expect(within(cleanup).getByRole("radiogroup", { name: "Mode" })).toBeInTheDocument();
    expect(within(cleanup).getByText("Deleted files can't be recovered.")).toBeInTheDocument();
    expect(within(cleanup).getByText("Music is never deleted.")).toBeInTheDocument();
    expect(within(cleanup).getByRole("button", { name: "Run report now" })).toBeInTheDocument();
  });

  it("asks before a dirty cleanup's Close drops the edit", async () => {
    const user = userEvent.setup();
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);
    const cleanup = screen.getByRole("region", { name: /^Watched-media cleanup$/ });
    await user.click(await within(cleanup).findByRole("button", { name: "Edit cleanup" }));
    const margin = await within(cleanup).findByRole("textbox", {
      name: "Hours to wait after the last watch",
    });
    await user.type(margin, "0");

    await user.click(within(cleanup).getByRole("button", { name: "Close cleanup" }));

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
  });

  it("keeps the browse roots in Advanced at the foot, Edit opening them in place", async () => {
    const user = userEvent.setup();
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);
    const advanced = screen.getByRole("region", { name: /^Advanced$/ });

    const row = await within(advanced).findByText("Browse roots");
    await waitFor(() =>
      expect(rowText(row)).toBe(
        "Browse roots Folder picker opens /library/tv, /library/movies, /music, /library/downloadsEdit",
      ),
    );
    await user.click(within(advanced).getByRole("button", { name: "Edit Browse roots" }));
    expect(within(advanced).getByRole("textbox", { name: "Browse root 1" })).toHaveValue(
      "/library/tv",
    );
  });

  it("opens the browse roots on a link to their anchor", async () => {
    renderWithProviders(<MediaStorage />, ["/admin/settings/library#browse-roots"]);

    expect(await screen.findByRole("textbox", { name: "Browse root 1" })).toBeInTheDocument();
  });
});

describe("Library section below lg", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
    server.use(...libraryHandlers(makeLibraryMockup(NOW)));
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("lists the roots, the scan with Review, the subtitles, the cleanup and Advanced as rows pushing their pages", async () => {
    renderWithProviders(<MediaStorage />, ["/admin/settings/library"]);

    const movies = await screen.findByRole("link", { name: /\/library\/movies/ });
    expect(movies).toHaveTextContent("/library/movies Hardlinks · 23 movies");
    const scan = screen.getByRole("link", { name: /^Last scan/ });
    expect(scan).toHaveAttribute("href", "/admin/settings/library/scan");
    await waitFor(() => expect(scan).toHaveTextContent("Last scan 2 Nov Completed · 17 to review"));
    expect(await screen.findByRole("link", { name: "Review 5 folders" })).toHaveAttribute(
      "href",
      "/admin/library/review",
    );
    const subtitles = await screen.findByRole("link", { name: "Make subtitles Off" });
    expect(subtitles).toHaveAttribute("href", "/admin/settings/library/subtitles");
    const cleanup = await screen.findByRole("link", { name: /^Delete watched/ });
    expect(cleanup).toHaveAttribute("href", "/admin/settings/library/cleanup");
    expect(cleanup).toHaveTextContent("Delete watched Daily 05:00 · 3 of 5 accounts");
    const browse = screen.getByRole("link", { name: /^Browse roots/ });
    expect(browse).toHaveAttribute("href", "/admin/settings/library/browse-roots");
    expect(browse).toHaveTextContent("Browse roots 4 folders");
  });
});
