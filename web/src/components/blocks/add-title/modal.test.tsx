import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes, useLocation } from "react-router";
import { Toaster } from "sonner";
import { http, HttpResponse } from "msw";
import { useState } from "react";
import { useQuery } from "@tanstack/react-query";

import type {
  AlbumCandidateView,
  ArtistCandidateView,
  ArtistDetailView,
  MetadataProfileView,
  MovieCandidateView,
  QualityProfileView,
  RootFolderView,
  SeriesCandidateView,
} from "@/lib/api";
import { api } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import {
  METADATA_PROFILE,
  QUALITY_PROFILE,
  HD_ENGLISH,
  LIBRARY_MOVIES,
  ROOT_FOLDER,
  apiError,
  makeAlbum,
  makeArtist,
  makeArtistDetail,
  makeOdysseyCandidates,
} from "@/test/fixtures";
import { AddTitleModal, type AddTitleModalProps } from "@/components/blocks/add-title/modal";
import {
  classesOf,
  expectCaption,
  expectText,
  FOCUS_VISIBLE,
  HOVER,
  surfaceOf,
} from "@/test/contrast";
import type { AddTitleKind } from "@/store/add-title";

const MOVIE_CANDIDATE: MovieCandidateView = {
  overview: "Paul Atreides unites with the Fremen.",
  poster_url: "https://img.example/dune2.jpg",
  title: "Dune: Part Two",
  tmdb_id: 693134,
  year: 2024,
  library: null,
};

const SERIES_CANDIDATE: SeriesCandidateView = {
  overview: "Innies and outies.",
  poster_url: null,
  title: "Severance",
  tmdb_id: 95396,
  year: 2022,
  library: null,
};

const SERIES_CANDIDATE_NO_TVDB: SeriesCandidateView = {
  overview: "An unlinked match.",
  poster_url: null,
  title: "Unlinked Show",
  tmdb_id: 999,
  year: 2020,
  library: null,
};

const SERIES_CANDIDATE_UNADDABLE: SeriesCandidateView = {
  overview: "No ids at all.",
  poster_url: null,
  title: "Idless Show",
  tmdb_id: null,
  year: 2019,
  library: null,
};

const ARTIST_CANDIDATE: ArtistCandidateView = {
  country: "GB",
  disambiguation: "English rock band",
  mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
  name: "Radiohead",
  sort_name: "Radiohead",
  library: null,
};

const ALBUM_CANDIDATE: AlbumCandidateView = {
  artist_mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
  artist_name: "Radiohead",
  cover_art_url:
    "https://coverartarchive.org/release-group/b1392450-e666-3926-a536-22c65f834433/front-500",
  mb_id: "b1392450-e666-3926-a536-22c65f834433",
  release_type: "Album",
  title: "OK Computer",
  year: 1997,
  library: null,
  artist_id: null,
};

const VA_COMPILATION_CANDIDATE: AlbumCandidateView = {
  artist_mb_id: "89ad4ac3-39f7-470e-963a-56509c546377",
  artist_name: "Various Artists",
  cover_art_url:
    "https://coverartarchive.org/release-group/1b022e01-4da6-387b-8658-8678046e4cef/front-500",
  mb_id: "1b022e01-4da6-387b-8658-8678046e4cef",
  release_type: "Compilation",
  title: "Now That's Music",
  year: 2001,
  library: null,
  artist_id: null,
};

const CREDITLESS_ALBUM_CANDIDATE: AlbumCandidateView = {
  artist_mb_id: null,
  artist_name: null,
  cover_art_url:
    "https://coverartarchive.org/release-group/c0d8e1a2-3b4c-5d6e-7f80-91a2b3c4d5e6/front-500",
  mb_id: "c0d8e1a2-3b4c-5d6e-7f80-91a2b3c4d5e6",
  release_type: "Ep",
  title: "Creditless EP",
  year: null,
  library: null,
  artist_id: null,
};

const COMPILATIONS_PROFILE: MetadataProfileView = {
  allowed_release_types: ["Compilation"],
  created_at: "2024-01-01T00:00:00Z",
  id: 3,
  is_default: false,
  kind: "Compilations",
  name: "Compilations",
  seeded: true,
};

// The default is listed after the profiles that allow more, as the seeds list.
const ALBUMS_ONLY_PROFILE: MetadataProfileView = {
  allowed_release_types: ["Album"],
  created_at: "2024-01-01T00:00:00Z",
  id: 4,
  is_default: true,
  kind: "AlbumsOnly",
  name: "Albums only",
  seeded: true,
};

const TV_ROOT_FOLDER: RootFolderView = {
  ...ROOT_FOLDER,
  id: 2,
  media_type: "tv",
  path: "/mnt/media/tv",
};

const TV_QUALITY_PROFILE: QualityProfileView = {
  ...QUALITY_PROFILE,
  id: 2,
  media_type: "tv",
  name: "HD TV",
};

const MUSIC_ROOT_FOLDER: RootFolderView = {
  ...ROOT_FOLDER,
  id: 3,
  media_type: "music",
  path: "/mnt/media/music",
};

const MUSIC_QUALITY_PROFILE: QualityProfileView = {
  ...QUALITY_PROFILE,
  id: 3,
  language: "any",
  media_type: "music",
  name: "Lossless",
};

function stubConfig() {
  server.use(
    http.get("/api/root-folders", () =>
      HttpResponse.json([ROOT_FOLDER, TV_ROOT_FOLDER, MUSIC_ROOT_FOLDER]),
    ),
    http.get("/api/quality-profiles", () =>
      HttpResponse.json([QUALITY_PROFILE, TV_QUALITY_PROFILE, MUSIC_QUALITY_PROFILE]),
    ),
    http.get("/api/metadata-profiles", () =>
      HttpResponse.json([METADATA_PROFILE, COMPILATIONS_PROFILE, ALBUMS_ONLY_PROFILE]),
    ),
    // The music add-search is blended: every artist-kind open also
    // queries the album lookup, so it needs a default (empty) stub.
    http.get("/api/albums/lookup", () => HttpResponse.json([])),
    // An album pick reads the library's artists to tell whether it holds the album's artist.
    http.get("/api/artists", () => HttpResponse.json([])),
  );
}

const HELD_RADIOHEAD = makeArtist({ id: 77, mb_id: ALBUM_CANDIDATE.artist_mb_id ?? "" });

const NEW_RADIOHEAD = makeArtistDetail({
  artist: makeArtist({ id: 9, mb_id: ALBUM_CANDIDATE.artist_mb_id ?? "" }),
  albums: [
    makeAlbum({ id: 30, artist_id: 9, title: "Kid A", monitored: false }),
    makeAlbum({ id: 31, artist_id: 9, title: "OK Computer" }),
  ],
});

function stubAlbumOfNewArtist() {
  stubAlbumOfHeldArtist();
  server.use(http.get("/api/artists", () => HttpResponse.json([])));
}

function stubAddedArtist(detail: ArtistDetailView | null) {
  const bodies: unknown[] = [];
  server.use(
    http.post("/api/artists", async ({ request }) => {
      bodies.push(await request.json());
      return HttpResponse.json(NEW_RADIOHEAD.artist, { status: 201 });
    }),
    http.get("/api/artists/9", () =>
      detail === null ? apiError(500, "internal", "unreadable") : HttpResponse.json(detail),
    ),
  );
  return { bodies };
}

function CurrentPath() {
  return <p>{`At ${useLocation().pathname}`}</p>;
}

function renderAlbumPick() {
  return renderWithProviders(
    <>
      <ControlledModal
        opening={{ step: "search", kind: "artist", query: "" }}
        detailPath="/admin/albums/:id"
      />
      <CurrentPath />
      <Toaster />
    </>,
    ["/admin/artists"],
  );
}

async function pickOkComputer() {
  const user = userEvent.setup();
  await user.type(screen.getByLabelText("MusicBrainz search"), "ok computer");
  await user.click(screen.getByRole("button", { name: "Search" }));
  await user.click(await screen.findByRole("button", { name: /OK Computer/ }));
  return user;
}

function stubAlbumOfHeldArtist() {
  stubConfig();
  server.use(
    http.get("/api/artists/lookup", () => HttpResponse.json([])),
    http.get("/api/albums/lookup", () => HttpResponse.json([ALBUM_CANDIDATE])),
    http.get("/api/artists", () => HttpResponse.json([HELD_RADIOHEAD])),
  );
}

// Settings › Quality's list, mounted beside the modal as it would be in another tab.
function ProfilesReader() {
  useQuery({
    queryKey: queryKeys.qualityProfiles(),
    queryFn: ({ signal }) => api.listQualityProfiles(signal),
  });
  return null;
}

function ControlledModal({
  opening,
  detailPath,
}: Pick<AddTitleModalProps, "opening"> & { detailPath: string }) {
  const [open, setOpen] = useState(true);
  return (
    <Routes>
      <Route
        path="/admin/*"
        element={<AddTitleModal opening={opening} open={open} onOpenChange={setOpen} />}
      />
      <Route path={detailPath} element={<div>Detail page</div>} />
    </Routes>
  );
}

function renderModal(
  kind: AddTitleKind,
  initialQuery = "",
  initialEntries: string[] = ["/admin/movies"],
) {
  const detailPath =
    kind === "movie"
      ? "/admin/movies/:id"
      : kind === "series"
        ? "/admin/series/:id"
        : "/admin/artists/:id";
  return renderWithProviders(
    <>
      <ControlledModal
        opening={{ step: "search", kind, query: initialQuery }}
        detailPath={detailPath}
      />
      <Toaster />
    </>,
    initialEntries,
  );
}

function odysseyCandidate(): MovieCandidateView {
  const [odyssey] = makeOdysseyCandidates().movies;
  if (odyssey === undefined) {
    throw new Error("the Odyssey fixture lists a movie");
  }
  return odyssey;
}

describe("AddTitleModal", () => {
  it("shows the pre-search empty state before any query", () => {
    stubConfig();
    renderModal("movie");
    expect(screen.getByText("Search TMDB to add a movie")).toBeInTheDocument();
  });

  it("renders lookup results as selectable rows", async () => {
    const user = userEvent.setup();
    stubConfig();
    let lookupUrl = "";
    server.use(
      http.get("/api/movies/lookup", ({ request }) => {
        lookupUrl = request.url;
        return HttpResponse.json([MOVIE_CANDIDATE]);
      }),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));

    expect(await screen.findByText(/Dune: Part Two/)).toBeInTheDocument();
    expect(new URL(lookupUrl).searchParams.get("query")).toBe("dune");
  });

  it("shows the zero-results empty state when nothing matches", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([])));

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "zzzz");
    await user.click(screen.getByRole("button", { name: "Search" }));

    expect(await screen.findByText("No matches")).toBeInTheDocument();
  });

  it("surfaces a lookup error and retries on demand", async () => {
    const user = userEvent.setup();
    stubConfig();
    let calls = 0;
    server.use(
      http.get("/api/movies/lookup", () => {
        calls += 1;
        if (calls === 1) {
          return apiError(502, "upstream", "tmdb unreachable");
        }
        return HttpResponse.json([MOVIE_CANDIDATE]);
      }),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));

    expect(await screen.findByText("tmdb unreachable")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));

    expect(await screen.findByText(/Dune: Part Two/)).toBeInTheDocument();
  });

  it("configures and adds a movie, then navigates to its detail page", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));
    let posted: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/movies", async ({ request }) => {
        posted = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(
          { id: 42, title: "Dune: Part Two", release_gate: null },
          { status: 201 },
        );
      }),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));

    // Wait for the configure step's defaults (filtered to movie media_type).
    expect(await screen.findByText("Root folder")).toBeInTheDocument();
    // cider decides when the search starts: the dialog asks nothing about it.
    expect(screen.queryByRole("combobox", { name: "Start searching" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add movie" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    expect(await screen.findByText("Added “Dune: Part Two”, searching now")).toBeInTheDocument();
    expect(posted).toEqual({
      tmdb_id: 693134,
      root_folder_id: 1,
      quality_profile_id: 1,
      monitored: true,
    });
  });

  it("re-reads the quality profiles once a title is added, so its profile counts it", async () => {
    const user = userEvent.setup();
    stubConfig();
    let profileReads = 0;
    server.use(
      http.get("/api/quality-profiles", () => {
        profileReads += 1;
        return HttpResponse.json([QUALITY_PROFILE, TV_QUALITY_PROFILE, MUSIC_QUALITY_PROFILE]);
      }),
      http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])),
      http.post("/api/movies", () =>
        HttpResponse.json({ id: 42, title: "Dune: Part Two", release_gate: null }, { status: 201 }),
      ),
    );
    renderWithProviders(
      <>
        <ProfilesReader />
        <ControlledModal
          opening={{ step: "search", kind: "movie", query: "" }}
          detailPath="/admin/movies/:id"
        />
      </>,
      ["/admin/movies"],
    );
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));
    expect(await screen.findByText("Root folder")).toBeInTheDocument();
    const before = profileReads;

    await user.click(screen.getByRole("button", { name: "Add movie" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    await waitFor(() => expect(profileReads).toBeGreaterThan(before));
  });

  it("hides the monitor toggle on a movie add (a movie is monitored by definition)", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));

    await screen.findByText("Root folder");
    expect(screen.queryByText("Monitor movie")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("switch", { name: "Monitor Dune: Part Two" }),
    ).not.toBeInTheDocument();
    // Nor does it offer a search switch: the server starts the search itself.
    expect(screen.queryByText("Search for missing on save")).not.toBeInTheDocument();
  });

  it("adds a series with the tv-typed defaults and season monitor", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE])));
    let posted: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/series", async ({ request }) => {
        posted = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 7, title: "Severance" }, { status: 201 });
      }),
    );

    renderModal("series");
    await user.type(screen.getByLabelText("TMDB search"), "severance");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Severance/ }));

    expect(await screen.findByText("Monitor seasons")).toBeInTheDocument();
    // Series keep their monitor toggle (only movies lose it).
    expect(screen.getByRole("switch", { name: "Monitor all episodes" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add series" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    // tv-typed root folder / profile (id 2), not the movie-typed id-1 fixtures.
    expect(posted).toEqual({
      tmdb_id: 95396,
      root_folder_id: 2,
      quality_profile_id: 2,
      season_monitor: "LatestOnly",
      monitored: true,
    });
  });

  it("adds a tvdb-less series candidate via its tmdb id", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE_NO_TVDB])));
    let posted: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/series", async ({ request }) => {
        posted = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 8, title: "Unlinked Show" }, { status: 201 });
      }),
    );

    renderModal("series");
    await user.type(screen.getByLabelText("TMDB search"), "unlinked");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Unlinked Show/ }));

    const addButton = await screen.findByRole("button", { name: "Add series" });
    expect(addButton).not.toBeDisabled();
    // No genuinely-unaddable banner when a tmdb id is present.
    expect(screen.queryByText(/no TMDB id/)).not.toBeInTheDocument();
    await user.click(addButton);

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    expect(posted).toEqual({
      tmdb_id: 999,
      root_folder_id: 2,
      quality_profile_id: 2,
      season_monitor: "LatestOnly",
      monitored: true,
    });
  });

  it("blocks and banners a series candidate with no tmdb id", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE_UNADDABLE])),
    );
    let postCalled = false;
    server.use(
      http.post("/api/series", () => {
        postCalled = true;
        return HttpResponse.json({ id: 1, title: "Idless Show" }, { status: 201 });
      }),
    );

    renderModal("series");
    await user.type(screen.getByLabelText("TMDB search"), "idless");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Idless Show/ }));

    expect(await screen.findByText(/no TMDB id/)).toBeInTheDocument();
    const addButton = await screen.findByRole("button", { name: "Add series" });
    expect(addButton).toBeDisabled();
    await user.click(addButton);
    expect(postCalled).toBe(false);
  });

  it("banners a Settings link and disables Add when no movie root folder is configured", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([TV_ROOT_FOLDER, MUSIC_ROOT_FOLDER])),
      http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));

    expect(await screen.findByText(/No root folder is configured for movies/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Settings/ })).toHaveAttribute(
      "href",
      "/admin/settings/library#root-folders",
    );
    expect(screen.getByRole("button", { name: "Add movie" })).toBeDisabled();
  });

  it("banners the series noun when no tv root folder is configured", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([ROOT_FOLDER, MUSIC_ROOT_FOLDER])),
      http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE])),
    );

    renderModal("series");
    await user.type(screen.getByLabelText("TMDB search"), "severance");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Severance/ }));

    expect(await screen.findByText(/No root folder is configured for series/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Settings/ })).toHaveAttribute(
      "href",
      "/admin/settings/library#root-folders",
    );
    expect(screen.getByRole("button", { name: "Add series" })).toBeDisabled();
  });

  it("banners the music noun when no music root folder is configured", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([ROOT_FOLDER, TV_ROOT_FOLDER])),
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));

    expect(await screen.findByText(/No root folder is configured for music/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Settings/ })).toHaveAttribute(
      "href",
      "/admin/settings/library#root-folders",
    );
    expect(screen.getByRole("button", { name: "Add artist" })).toBeDisabled();
  });

  it("renders no root-folder notice when a root folder exists for the kind", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));

    expect(await screen.findByText("Root folder")).toBeInTheDocument();
    expect(screen.queryByText(/No root folder is configured/)).not.toBeInTheDocument();
  });

  it("surfaces a failed add and stays open (no false success)", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));
    server.use(
      http.post("/api/movies", () => apiError(409, "conflict", "Movie already in library.")),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));
    await user.click(await screen.findByRole("button", { name: "Add movie" }));

    expect(await screen.findByText("Movie already in library.")).toBeInTheDocument();
    // The configure step is still mounted — the add did not falsely succeed.
    expect(screen.queryByText("Detail page")).not.toBeInTheDocument();
  });

  it("goes back from configure to the results list", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));

    await user.click(await screen.findByRole("button", { name: /Back to results/ }));
    await waitFor(() => expect(screen.getByLabelText("TMDB search")).toBeInTheDocument());
    expect(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Search" }),
    ).toBeInTheDocument();
  });

  it("renders artist lookup results with a country/disambiguation line", async () => {
    const user = userEvent.setup();
    stubConfig();
    let lookupUrl = "";
    server.use(
      http.get("/api/artists/lookup", ({ request }) => {
        lookupUrl = request.url;
        return HttpResponse.json([ARTIST_CANDIDATE]);
      }),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));

    expect(await screen.findByText("Radiohead")).toBeInTheDocument();
    expect(screen.getByText("GB · English rock band")).toBeInTheDocument();
    expect(new URL(lookupUrl).searchParams.get("query")).toBe("radiohead");
  });

  it("adds an artist with music-typed defaults and the metadata profile", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])));
    let posted: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/artists", async ({ request }) => {
        posted = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 9, name: "Radiohead" }, { status: 201 });
      }),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));

    // The artist configure step exposes the metadata-profile control.
    expect(await screen.findByText("Metadata profile")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Add artist" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    // music-typed root folder / quality profile (id 3), plus the default metadata
    // profile (id 4), not the first listed.
    expect(posted).toEqual({
      mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
      root_folder_id: 3,
      quality_profile_id: 3,
      metadata_profile_id: 4,
      monitored: true,
    });
  });

  it("toasts that an added artist is searched now, and sends no search of its own", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
      http.post("/api/artists", () =>
        HttpResponse.json({ id: 9, name: "Radiohead", monitored: true }, { status: 201 }),
      ),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));
    await user.click(await screen.findByRole("button", { name: "Add artist" }));

    // No search-missing stub: a search request from the dialog would fail the test.
    expect(await screen.findByText("Added “Radiohead”, searching now")).toBeInTheDocument();
  });

  it("toasts the day an added movie not out yet starts searching", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])),
      http.post("/api/movies", () =>
        HttpResponse.json(
          {
            id: 42,
            title: "Dune: Part Two",
            release_gate: { release: "cinema", opens_at: "2099-12-03T12:00:00+00:00" },
          },
          { status: 201 },
        ),
      ),
    );

    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Dune: Part Two/ }));
    await user.click(await screen.findByRole("button", { name: "Add movie" }));

    expect(
      await screen.findByText(/^Added “Dune: Part Two”, searching from 3 Dec/),
    ).toBeInTheDocument();
  });

  it("toasts that an unmonitored series was added, with no search", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE])),
      http.post("/api/series", () =>
        HttpResponse.json({ id: 7, title: "Severance", monitored: false }, { status: 201 }),
      ),
    );

    renderModal("series");
    await user.type(screen.getByLabelText("TMDB search"), "severance");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Severance/ }));
    await user.click(await screen.findByRole("button", { name: "Add series" }));

    expect(await screen.findByText("Added “Severance”")).toBeInTheDocument();
  });

  it("opens the R2-06 Add dialog on a looked-up candidate, with no search to go back to", async () => {
    const user = userEvent.setup();
    stubDesktop();
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([LIBRARY_MOVIES])),
      http.get("/api/quality-profiles", () => HttpResponse.json([HD_ENGLISH])),
    );
    let posted: unknown = null;
    server.use(
      http.post("/api/movies", async ({ request }) => {
        posted = await request.json();
        return HttpResponse.json(
          { id: 50, title: "2001: A Space Odyssey", release_gate: null },
          { status: 201 },
        );
      }),
    );
    renderWithProviders(
      <ControlledModal
        opening={{ step: "add", pick: { kind: "movie", candidate: odysseyCandidate() } }}
        detailPath="/admin/movies/:id"
      />,
      ["/admin/movies"],
    );

    const dialog = await screen.findByRole("dialog", { name: "2001: A Space Odyssey" });
    expect(await within(dialog).findByText("Movie · 1968 · TMDB")).toBeInTheDocument();
    expect(await within(dialog).findByRole("combobox", { name: "Root folder" })).toHaveTextContent(
      "/library/movies",
    );
    expect(within(dialog).getByRole("combobox", { name: "Quality profile" })).toHaveTextContent(
      "HD English",
    );
    expect(within(dialog).getByText("Wants WEB-DL 1080p in English")).toBeInTheDocument();
    expect(within(dialog).queryByRole("combobox", { name: "Start searching" })).toBeNull();
    expect(within(dialog).queryByRole("switch", { name: "Search for missing on save" })).toBeNull();
    expect(within(dialog).queryByRole("button", { name: /Back to results/ })).toBeNull();
    expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeInTheDocument();
    const add = within(dialog).getByRole("button", { name: "Add movie" });
    expect(add.dataset.variant).toBe("default");
    expect(dialog).toHaveClass("sm:max-w-130");

    await user.click(add);
    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    expect(posted).toMatchObject({ tmdb_id: 62, root_folder_id: 1, quality_profile_id: 1 });
  });

  it("is a bottom sheet on the phone, Add full width and no Cancel", async () => {
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([LIBRARY_MOVIES])),
      http.get("/api/quality-profiles", () => HttpResponse.json([HD_ENGLISH])),
    );
    renderWithProviders(
      <ControlledModal
        opening={{ step: "add", pick: { kind: "movie", candidate: odysseyCandidate() } }}
        detailPath="/admin/movies/:id"
      />,
      ["/admin/movies"],
    );

    const dialog = await screen.findByRole("dialog", { name: "2001: A Space Odyssey" });
    expect(dialog).toHaveClass("bottom-0", "rounded-t-2xl");
    const add = await within(dialog).findByRole("button", { name: "Add movie" });
    expect(add).toHaveClass("h-11", "w-full");
    expect(within(dialog).queryByRole("button", { name: "Cancel" })).toBeNull();
    expect(within(dialog).getByRole("combobox", { name: "Root folder" })).toHaveClass(
      "data-[size=default]:h-11",
    );
  });

  it("loads the candidate's artwork through the artwork proxy, never from its origin", async () => {
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([LIBRARY_MOVIES])),
      http.get("/api/quality-profiles", () => HttpResponse.json([HD_ENGLISH])),
    );
    renderWithProviders(
      <ControlledModal
        opening={{ step: "add", pick: { kind: "movie", candidate: MOVIE_CANDIDATE } }}
        detailPath="/admin/movies/:id"
      />,
      ["/admin/movies"],
    );

    const dialog = await screen.findByRole("dialog", { name: "Dune: Part Two" });
    await within(dialog).findByRole("button", { name: "Add movie" });
    expect(dialog.querySelector("img")).toHaveAttribute(
      "src",
      `/api/artwork?url=${encodeURIComponent("https://img.example/dune2.jpg")}`,
    );
  });

  it("posts monitored=false when the artist monitored toggle is off", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])));
    let posted: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/artists", async ({ request }) => {
        posted = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 9, name: "Radiohead" }, { status: 201 });
      }),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));

    await user.click(await screen.findByRole("switch", { name: "Monitor all albums" }));
    await user.click(screen.getByRole("button", { name: "Add artist" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    expect(posted).toMatchObject({ monitored: false });
  });

  it("disables the artist add until a metadata profile is available", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/metadata-profiles", () => HttpResponse.json([])),
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));

    expect(await screen.findByText("Metadata profile")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add artist" })).toBeDisabled();
  });

  it("preselects no metadata profile when none is the default", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/metadata-profiles", () =>
        HttpResponse.json([METADATA_PROFILE, COMPILATIONS_PROFILE]),
      ),
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));

    expect(await screen.findByText("Metadata profile")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add artist" })).toBeDisabled();
  });

  it("surfaces an artist lookup failure in the shared error state", async () => {
    const user = userEvent.setup();
    stubConfig();
    let calls = 0;
    server.use(
      http.get("/api/artists/lookup", () => {
        calls += 1;
        if (calls === 1) {
          return apiError(503, "unconfigured", "MusicBrainz is not configured.");
        }
        return HttpResponse.json([ARTIST_CANDIDATE]);
      }),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));

    expect(await screen.findByText("MusicBrainz is not configured.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Radiohead")).toBeInTheDocument();
  });

  it.each([
    ["movie", "TMDB search", "/api/movies/lookup", "Movies need a TMDB key", "Add TMDB key"],
    ["series", "TMDB search", "/api/series/lookup", "Series need a TMDB key", "Add TMDB key"],
    [
      "artist",
      "MusicBrainz search",
      "/api/artists/lookup",
      "Music needs a contact email",
      "Add MusicBrainz email",
    ],
  ] as const)(
    "says what a library that is off needs in place of the %s results, and its link closes the dialog",
    async (kind, field, route, title, action) => {
      const user = userEvent.setup();
      stubConfig();
      const off = () => apiError(503, "unavailable", "library disabled");
      server.use(http.get(route, off), http.get("/api/albums/lookup", off));

      renderModal(kind);
      await user.type(screen.getByLabelText(field), "alien");
      await user.click(screen.getByRole("button", { name: "Search" }));

      expect(await screen.findByText(title)).toBeInTheDocument();
      expect(screen.queryByText("library disabled")).toBeNull();
      expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
      const link = screen.getByRole("link", { name: action });
      expect(link).toHaveAttribute("href", "/admin/settings/plex#metadata");
      await user.click(link);
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    },
  );

  it("blends artist and album candidates into one labelled list", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
      http.get("/api/albums/lookup", () =>
        HttpResponse.json([ALBUM_CANDIDATE, VA_COMPILATION_CANDIDATE]),
      ),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));

    // The artist row and both album rows render together, labelled by type.
    expect(await screen.findByText("Radiohead")).toBeInTheDocument();
    expect(screen.getByText(/OK Computer/)).toBeInTheDocument();
    expect(screen.getByText("Radiohead · Album")).toBeInTheDocument();
    expect(screen.getByText(/Now That's Music/)).toBeInTheDocument();
    expect(screen.getByText("Various Artists · Compilation")).toBeInTheDocument();
    expect(screen.getByText("Artist")).toBeInTheDocument();
  });

  it("adds an album of a new artist with no profile or monitor field, and opens the album", async () => {
    stubAlbumOfNewArtist();
    const { bodies } = stubAddedArtist(NEW_RADIOHEAD);

    renderAlbumPick();
    const user = await pickOkComputer();
    const dialog = await screen.findByRole("dialog", { name: "OK Computer" });

    expect(
      await within(dialog).findByText("This adds Radiohead too, and gets only this album."),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("combobox", { name: "Metadata profile" })).toBeNull();
    expect(within(dialog).queryByRole("switch")).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Add album" }));

    expect(await screen.findByText("At /admin/albums/31")).toBeInTheDocument();
    expect(await screen.findByText("Added “OK Computer”, searching now")).toBeInTheDocument();
    expect(bodies).toEqual([
      {
        mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
        root_folder_id: 3,
        quality_profile_id: 3,
        metadata_profile_id: 4,
        monitored: true,
        release_group_mb_id: "b1392450-e666-3926-a536-22c65f834433",
      },
    ]);
  });

  it("opens the artist when the album cannot be read back", async () => {
    stubAlbumOfNewArtist();
    stubAddedArtist(null);

    renderAlbumPick();
    const user = await pickOkComputer();
    await user.click(await screen.findByRole("button", { name: "Add album" }));

    expect(await screen.findByText("At /admin/artists/9")).toBeInTheDocument();
    expect(await screen.findByText("Added “OK Computer”")).toBeInTheDocument();
  });

  it("shows the refusal for an album another artist holds", async () => {
    stubAlbumOfNewArtist();
    server.use(
      http.post("/api/artists", () =>
        apiError(
          409,
          "conflict",
          "release group b1392450-e666-3926-a536-22c65f834433 is another artist's album in the library; nothing was added",
        ),
      ),
    );

    renderAlbumPick();
    const user = await pickOkComputer();
    await user.click(await screen.findByRole("button", { name: "Add album" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      /is another artist's album in the library; nothing was added/,
    );
    expect(screen.getByText("At /admin/artists")).toBeInTheDocument();
  });

  it("sends the default profile for an album pick", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([])),
      http.get("/api/albums/lookup", () => HttpResponse.json([VA_COMPILATION_CANDIDATE])),
    );
    const { bodies } = stubAddedArtist(null);

    renderAlbumPick();
    await user.type(screen.getByLabelText("MusicBrainz search"), "now");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Now That's Music/ }));
    await user.click(await screen.findByRole("button", { name: "Add album" }));

    expect(await screen.findByText("At /admin/artists/9")).toBeInTheDocument();
    // Albums only (id 4) leaves compilations out: it decides the artist's later
    // releases, never the picked one.
    expect(bodies).toMatchObject([
      {
        mb_id: "89ad4ac3-39f7-470e-963a-56509c546377",
        metadata_profile_id: 4,
        release_group_mb_id: "1b022e01-4da6-387b-8658-8678046e4cef",
      },
    ]);
  });

  it("blocks and banners a creditless album candidate", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([])),
      http.get("/api/albums/lookup", () => HttpResponse.json([CREDITLESS_ALBUM_CANDIDATE])),
    );
    let postCalled = false;
    server.use(
      http.post("/api/artists", () => {
        postCalled = true;
        return HttpResponse.json({ id: 1, name: "X" }, { status: 201 });
      }),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "creditless");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Creditless EP/ }));

    expect(await screen.findByText(/no artist credit/)).toBeInTheDocument();
    expect(screen.queryByText(/gets only this album/)).toBeNull();
    const addButton = await screen.findByRole("button", { name: "Add album" });
    expect(addButton).toBeDisabled();
    await user.click(addButton);
    expect(postCalled).toBe(false);
  });

  it("opens the existing artist when an artist add hits a 409", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
      http.post("/api/artists", () => apiError(409, "conflict", "artist already exists")),
      http.get("/api/artists", () => HttpResponse.json([HELD_RADIOHEAD])),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await user.click(await screen.findByRole("button", { name: /Radiohead/ }));
    await user.click(await screen.findByRole("button", { name: "Add artist" }));

    // Instead of dead-ending on the conflict, the modal resolves the existing
    // artist by mbid and navigates to it.
    expect(await screen.findByText("Detail page")).toBeInTheDocument();
  });

  it("adds just the album to an artist already in the library and opens its page", async () => {
    stubAlbumOfHeldArtist();
    let posted: { path: string; body: unknown } | null = null;
    server.use(
      http.post("/api/artists/:id/albums", async ({ request, params }) => {
        posted = { path: `/api/artists/${String(params.id)}/albums`, body: await request.json() };
        return HttpResponse.json(makeAlbum({ id: 31, artist_id: 77 }), { status: 201 });
      }),
    );

    renderAlbumPick();
    const user = await pickOkComputer();

    const dialog = await screen.findByRole("dialog", { name: "OK Computer" });
    expect(
      await within(dialog).findByText("Radiohead is in your library; this adds the album to it."),
    ).toBeInTheDocument();
    for (const field of ["Root folder", "Quality profile", "Metadata profile"]) {
      expect(within(dialog).queryByRole("combobox", { name: field })).toBeNull();
    }
    expect(within(dialog).queryByRole("switch")).toBeNull();
    expect(within(dialog).queryByRole("button", { name: "Add artist" })).toBeNull();

    await user.click(within(dialog).getByRole("button", { name: "Add album" }));

    expect(await screen.findByText("Detail page")).toBeInTheDocument();
    expect(await screen.findByText("Added “OK Computer”, searching now")).toBeInTheDocument();
    expect(posted).toEqual({
      path: "/api/artists/77/albums",
      body: { release_group_mb_id: "b1392450-e666-3926-a536-22c65f834433" },
    });
  });

  it("shows a refused album add in the dialog and stays open", async () => {
    stubAlbumOfHeldArtist();
    server.use(
      http.post("/api/artists/:id/albums", () =>
        apiError(
          409,
          "conflict",
          "release group b1392450-e666-3926-a536-22c65f834433 is another artist's album in the library; nothing was added",
        ),
      ),
    );

    renderAlbumPick();
    const user = await pickOkComputer();
    const dialog = await screen.findByRole("dialog", { name: "OK Computer" });
    await user.click(await within(dialog).findByRole("button", { name: "Add album" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      /is another artist's album in the library; nothing was added/,
    );
    expect(screen.queryByText("Detail page")).toBeNull();
  });

  it("shows a failed read of the library's artists with Retry, never the artist add", async () => {
    stubAlbumOfHeldArtist();
    let reads = 0;
    server.use(
      http.get("/api/artists", () => {
        reads += 1;
        return reads === 1
          ? apiError(500, "internal", "The library could not be read.")
          : HttpResponse.json([HELD_RADIOHEAD]);
      }),
    );

    renderAlbumPick();
    const user = await pickOkComputer();

    expect(await screen.findByText("The library could not be read.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add artist" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(
      await screen.findByText("Radiohead is in your library; this adds the album to it."),
    ).toBeInTheDocument();
  });

  it("shows partial results with a notice when only the album leg fails", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
      http.get("/api/albums/lookup", () => apiError(502, "upstream", "mb down")),
    );

    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));

    // The artist rows still render; the failed album leg is visibly flagged.
    expect(await screen.findByText("Radiohead")).toBeInTheDocument();
    expect(
      await screen.findByText(/Album search failed, so the results are partial/),
    ).toBeInTheDocument();
  });
});

async function searchAndPick(kind: AddTitleKind, label: string, query: string, pick: RegExp) {
  const user = userEvent.setup();
  renderModal(kind);
  await user.type(screen.getByLabelText(label), query);
  await user.click(screen.getByRole("button", { name: "Search" }));
  await user.click(await screen.findByRole("button", { name: pick }));
}

async function expectNoteAtAA(text: RegExp) {
  const note = (await screen.findByText(text)).closest("p");
  expectText("add-title error note", classesOf(note), surfaceOf(note));
}

describe("AddTitleModal palette A contrast", () => {
  it("keeps a candidate row's captions at AA when hovered or focused", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])));
    renderModal("movie");
    await user.type(screen.getByLabelText("TMDB search"), "dune");
    await user.click(screen.getByRole("button", { name: "Search" }));
    const row = await screen.findByRole("button", { name: /Dune: Part Two/ });
    expect(row.querySelector(".text-muted-foreground"), "a muted caption").not.toBeNull();
    for (const variants of [HOVER, FOCUS_VISIBLE]) {
      expectCaption(
        "candidate row",
        classesOf(row),
        "text-muted-foreground",
        surfaceOf(row),
        variants,
      );
    }
  });

  it("keeps the no-root-folder note and its Settings link at AA", async () => {
    stubConfig();
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([TV_ROOT_FOLDER, MUSIC_ROOT_FOLDER])),
      http.get("/api/movies/lookup", () => HttpResponse.json([MOVIE_CANDIDATE])),
    );
    await searchAndPick("movie", "TMDB search", "dune", /Dune: Part Two/);
    await expectNoteAtAA(/No root folder is configured for movies/);
    const link = screen.getByRole("link", { name: /Settings/ });
    expectText("note link", classesOf(link), surfaceOf(link));
  });

  it("keeps the unaddable-series note at AA", async () => {
    stubConfig();
    server.use(
      http.get("/api/series/lookup", () => HttpResponse.json([SERIES_CANDIDATE_UNADDABLE])),
    );
    await searchAndPick("series", "TMDB search", "idless", /Idless Show/);
    await expectNoteAtAA(/no TMDB id/);
  });

  it("keeps the creditless-album note at AA", async () => {
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([])),
      http.get("/api/albums/lookup", () => HttpResponse.json([CREDITLESS_ALBUM_CANDIDATE])),
    );
    await searchAndPick("artist", "MusicBrainz search", "creditless", /Creditless EP/);
    await expectNoteAtAA(/no artist credit/);
  });

  it("keeps the partial-results note at AA", async () => {
    const user = userEvent.setup();
    stubConfig();
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([ARTIST_CANDIDATE])),
      http.get("/api/albums/lookup", () => apiError(502, "upstream", "mb down")),
    );
    renderModal("artist");
    await user.type(screen.getByLabelText("MusicBrainz search"), "radiohead");
    await user.click(screen.getByRole("button", { name: "Search" }));
    await expectNoteAtAA(/Album search failed, so the results are partial/);
  });
});
