import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, Route, Routes } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MicVocal, Search } from "lucide-react";
import { http } from "msw";
import type { ComponentProps, ComponentType } from "react";

import { tmdbImage } from "@/lib/tmdbImage";
import {
  DetailHeader,
  DetailRoute,
  FindReleasesButton,
  HeaderMenu,
  PrimaryAction,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { DropdownMenuItem } from "@/components/ui/dropdown-menu";
import { apiError } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { AlbumDetail } from "@/routes/admin/AlbumDetail";
import { ArtistDetail } from "@/routes/admin/ArtistDetail";
import { MovieDetail } from "@/routes/admin/MovieDetail";
import { SeriesDetail } from "@/routes/admin/SeriesDetail";

const COVER = "https://coverartarchive.org/release-group/6cd23996/front-500";

function renderHeader(props: Partial<ComponentProps<typeof DetailHeader>> = {}) {
  return render(
    <MemoryRouter>
      <PhoneSearchContext value={() => undefined}>
        <DetailHeader
          art={{ shape: "cover", src: COVER, alt: "", fallback: "disc" }}
          title="Take a Look Around (Remixes)"
          meta="Single · 2012 · The 2 Bears · Monitored"
          state={{ sentence: "4 of 5 tracks · track 1 is missing" }}
          actions={<button type="button">Search missing</button>}
          phoneActions={<button type="button">Search missing on the phone</button>}
          back={{ label: "The 2 Bears", to: "/admin/artists/3" }}
          {...props}
        />
      </PhoneSearchContext>
    </MemoryRouter>,
  );
}

describe("DetailHeader", () => {
  it("puts its note under the actions on both widths", () => {
    renderHeader({ note: "Searching starts on 3 Dec, then every 4 hours." });
    const phoneNote = screen.getByText("Searching starts on 3 Dec, then every 4 hours.");
    expect(
      screen
        .getByRole("button", { name: "Search missing on the phone" })
        .compareDocumentPosition(phoneNote) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it.each([
    { phone: true, sized: ["min-h-11"] },
    { phone: false, sized: ["h-9"] },
  ])("draws the primary action, off while busy: phone $phone", ({ phone, sized }) => {
    render(
      <PrimaryAction phone={phone} icon={Search} label="Search now" busy onAct={() => undefined} />,
    );
    const button = screen.getByRole("button", { name: "Search now" });
    expect(button).toBeDisabled();
    expect(button).toHaveClass(...sized);
  });

  it.each([
    { phone: true, sized: ["min-h-11"] },
    { phone: false, sized: ["h-9"] },
  ])("draws Find releases with its word: phone $phone", ({ phone, sized }) => {
    const onFind = vi.fn();
    const { container } = render(<FindReleasesButton phone={phone} onFind={onFind} />);
    const button = screen.getByRole("button", { name: "Find releases" });
    fireEvent.click(button);
    expect(onFind).toHaveBeenCalledOnce();
    expect(button).toHaveClass(...sized);
    expect(button).toHaveTextContent("Find releases");
    expect(container.querySelector("svg.lucide-list-filter")).not.toBeNull();
  });

  it.each([
    { width: "phone", action: "Search missing on the phone" },
    { width: "desktop", action: "Search missing" },
  ])("stands in one order on the $width, each part under the last", ({ width, action }) => {
    if (width === "desktop") {
      stubDesktop();
    }
    renderHeader({
      menu: <HeaderMenu label="More actions">{null}</HeaderMenu>,
      note: "Searching starts on 3 Dec.",
      alerts: <p role="alert">No indexer is enabled.</p>,
      about: { text: "A remix record." },
    });

    const parts = [
      screen.getByRole("link", { name: "The 2 Bears" }),
      screen.getByRole("button", { name: "More actions" }),
      screen.getByRole("heading", { level: 1 }),
      screen.getByText("Single · 2012 · The 2 Bears · Monitored"),
      screen.getByText("4 of 5 tracks · track 1 is missing"),
      screen.getByRole("button", { name: action }),
      screen.getByText("Searching starts on 3 Dec."),
      screen.getByRole("alert"),
      screen.getByRole("region", { name: "About" }),
    ];
    const inDocument = [...parts].sort((a, b) =>
      a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1,
    );
    expect(inDocument).toEqual(parts);
  });

  it("holds nothing under its title with no button and nothing to tell", () => {
    renderHeader({
      state: { sentence: null },
      actions: null,
      phoneActions: null,
      about: { text: null },
    });

    const header = screen.getByRole("banner");
    expect(header).toHaveTextContent(
      /^The 2 BearsTake a Look Around \(Remixes\)Single · 2012 · The 2 Bears · Monitored$/,
    );
    const meta = screen.getByText("Single · 2012 · The 2 Bears · Monitored");
    expect(meta.nextElementSibling).toBeNull();
    expect(header.lastElementChild).toContainElement(meta);
  });

  it("opens its menu and gives the focus back to it", async () => {
    const user = userEvent.setup();
    const onEdit = vi.fn();
    renderHeader({
      menu: (
        <HeaderMenu label="More actions">
          <DropdownMenuItem onSelect={onEdit}>Edit</DropdownMenuItem>
        </HeaderMenu>
      ),
    });

    const menu = screen.getByRole("button", { name: "More actions" });
    await user.click(menu);
    expect(menu).toHaveAttribute("aria-expanded", "true");
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));

    expect(onEdit).toHaveBeenCalledOnce();
    await waitFor(() => expect(menu).toHaveFocus());
  });

  it("leads with the back link, then the title, its meta line and its state", () => {
    renderHeader();

    expect(screen.getByRole("link", { name: "The 2 Bears" })).toHaveAttribute(
      "href",
      "/admin/artists/3",
    );
    expect(
      screen.getByRole("heading", { level: 1, name: "Take a Look Around (Remixes)" }),
    ).toBeInTheDocument();
    expect(screen.getByText("Single · 2012 · The 2 Bears · Monitored")).toBeInTheDocument();
    expect(screen.getByText("4 of 5 tracks · track 1 is missing")).toBeInTheDocument();
  });

  it("draws the art beside the title, 120 px from lg and 88 px below it", () => {
    const { container } = renderHeader();

    const art = container.querySelector("img");
    expect(art).toHaveAttribute("src", tmdbImage(COVER, "w500"));
    expect(art).toHaveClass("size-[88px]", "lg:size-[120px]", "rounded-md");
  });

  it("draws a poster 120×180 from lg and 88×132 below it, a film glyph with no image", () => {
    const { container } = renderHeader({
      art: { shape: "poster", src: null, alt: "", fallback: "film" },
    });
    const tile = container.querySelector("svg.lucide-film")?.parentElement;
    expect(tile).toHaveClass("h-[132px]", "w-[88px]", "lg:h-[180px]", "lg:w-[120px]");
  });

  it("falls back to the initials on a round art with no image, and when the image fails", () => {
    const { container } = renderHeader({
      art: { shape: "round", src: null, alt: "", fallback: { initials: "T" } },
    });
    expect(screen.getByText("T")).toHaveClass("rounded-full");
    expect(container.querySelector("img")).toBeNull();
  });

  it("falls back to the disc tile when the cover fails to load", () => {
    const { container } = renderHeader();
    const art = container.querySelector("img");
    if (art === null) {
      throw new Error("no cover");
    }
    fireEvent.error(art);
    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("svg")).not.toBeNull();
  });

  it("swaps the sentence for its phone form below lg and shows the detail under it", () => {
    renderHeader({
      state: {
        sentence: "4 of 5 tracks · track 1 is missing",
        phone: "4 of 5 tracks · track 1 missing",
        detail: "Next search 14:00",
      },
    });

    expect(screen.getByText("4 of 5 tracks · track 1 missing")).toBeInTheDocument();
    expect(screen.queryByText("4 of 5 tracks · track 1 is missing")).not.toBeInTheDocument();
    expect(screen.getByText("Next search 14:00")).toBeInTheDocument();
  });

  it("sets a video page's sentence 4 px lower and its detail line at body size from lg", () => {
    renderHeader({
      spacing: "video",
      state: { sentence: "S2E9 airs Fri 13 Nov", detail: "9.9 GB" },
    });

    expect(screen.getByText("S2E9 airs Fri 13 Nov")).toHaveClass("mt-2", "lg:mt-3");
    expect(screen.getByText("9.9 GB")).toHaveClass("lg:text-body");
  });

  it("sets a section's card 12 px under its heading on a video page", () => {
    render(<SectionHeading title="Seasons" count={2} spacing="video" />);
    expect(screen.getByRole("heading", { name: "Seasons" }).parentElement).toHaveClass("lg:mb-3");
  });

  it("sets a section's card 16 px under its heading on a music page", () => {
    render(<SectionHeading title="Tracks" count={5} />);
    expect(screen.getByRole("heading", { name: "Tracks" }).parentElement).toHaveClass("lg:mb-4");
  });

  it("holds the phone actions below lg, with no search button beside the back link", () => {
    renderHeader();

    expect(screen.getByRole("button", { name: "Search missing on the phone" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Search missing" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open search" })).not.toBeInTheDocument();
  });

  it("holds the desktop actions and the full sentence from lg, with no search button", () => {
    stubDesktop();
    renderHeader({ state: { sentence: "4 of 5 tracks · track 1 is missing", phone: "short" } });

    expect(screen.getByRole("button", { name: "Search missing" })).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Search missing on the phone" }),
    ).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open search" })).not.toBeInTheDocument();
    expect(screen.getByText("4 of 5 tracks · track 1 is missing")).toBeInTheDocument();
  });

  it("sets a long phone title in the section size", () => {
    renderHeader({ phoneTitle: "section" });
    expect(screen.getByRole("heading", { level: 1 })).toHaveClass(
      "text-page-title",
      "max-lg:text-section",
    );
  });

  it("draws a skeleton of the art's shape while loading", () => {
    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter initialEntries={["/admin/artists/3"]}>
          <Routes>
            <Route
              path="/admin/artists/:id"
              element={
                <DetailRoute
                  read={(id) => ({
                    queryKey: ["artists", id],
                    queryFn: () => new Promise<never>(() => undefined),
                  })}
                  shape="round"
                  noun="artist"
                  icon={MicVocal}
                  back={{ label: "Back to music", to: "/admin/artists" }}
                >
                  {() => null}
                </DetailRoute>
              }
            />
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>,
    );
    expect(screen.getByTestId("detail-header-skeleton")).toHaveAttribute("aria-hidden", "true");
  });
});

interface DetailPage {
  readonly noun: string;
  readonly notFound: string;
  readonly Page: ComponentType;
  readonly route: string;
  readonly id: number;
  readonly api: string;
  readonly back: { readonly label: string; readonly to: string };
}

const DETAIL_PAGES: readonly DetailPage[] = [
  {
    noun: "album",
    notFound: "Album not found",
    Page: AlbumDetail,
    route: "/admin/albums",
    id: 9,
    api: "/api/albums",
    back: { label: "Back to music", to: "/admin/artists" },
  },
  {
    noun: "artist",
    notFound: "Artist not found",
    Page: ArtistDetail,
    route: "/admin/artists",
    id: 9,
    api: "/api/artists",
    back: { label: "Back to music", to: "/admin/artists" },
  },
  {
    noun: "movie",
    notFound: "Movie not found",
    Page: MovieDetail,
    route: "/admin/movies",
    id: 99,
    api: "/api/movies",
    back: { label: "Back to movies", to: "/admin/movies" },
  },
  {
    noun: "series",
    notFound: "Series not found",
    Page: SeriesDetail,
    route: "/admin/series",
    id: 1,
    api: "/api/series",
    back: { label: "Back to series", to: "/admin/series" },
  },
];

describe.each(DETAIL_PAGES)("the $noun page", ({ noun, notFound, Page, route, id, api, back }) => {
  function renderPage() {
    return renderWithProviders(
      <Routes>
        <Route path={`${route}/:id`} element={<Page />} />
      </Routes>,
      [`${route}/${id}`],
    );
  }

  it(`reads an unknown ${noun} as not found, with a way back`, async () => {
    server.use(http.get(`${api}/${id}`, () => apiError(404, "not_found", "not found")));
    renderPage();

    expect(await screen.findByText(notFound)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: back.label })).toHaveAttribute("href", back.to);
  });

  it("shows a failed read with Retry", async () => {
    server.use(http.get(`${api}/${id}`, () => apiError(500, "internal", "database is locked")));
    renderPage();

    expect(await screen.findByText(`Couldn't load this ${noun}`)).toBeInTheDocument();
    expect(screen.getByText("database is locked")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });
});
