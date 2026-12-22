import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { QualityProfileRequest, QualityProfileView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { QualityProfilesGroup } from "@/routes/admin/settings/groups/QualityProfilesGroup";
import { apiError } from "@/test/fixtures";

const HD_MOVIES: QualityProfileView = {
  allowed: ["WebDl1080p", "BluRay1080p"],
  created_at: 1700000000,
  cutoff: "BluRay1080p",
  id: 1,
  language: "en",
  media_type: "movies",
  name: "HD English",
  preferred_order: ["BluRay1080p", "WebDl1080p"],
  seeded: true,
  title_count: 0,
  upgrade_allowed: true,
};

const HD_TV: QualityProfileView = {
  allowed: ["WebDl1080p", "BluRay1080p"],
  created_at: 1700000000,
  cutoff: "BluRay1080p",
  id: 2,
  language: "en",
  media_type: "tv",
  name: "HD English",
  preferred_order: ["BluRay1080p", "WebDl1080p"],
  seeded: true,
  title_count: 0,
  upgrade_allowed: true,
};

const MUSIC_HQ: QualityProfileView = {
  allowed: ["Flac", "Mp3_320", "Vorbis_High"],
  created_at: 1700000000,
  cutoff: "Flac",
  id: 3,
  language: "any",
  media_type: "music",
  name: "High Quality",
  preferred_order: ["Flac", "Mp3_320", "Vorbis_High"],
  seeded: true,
  title_count: 0,
  upgrade_allowed: true,
};

const SECOND_MOVIES: QualityProfileView = {
  allowed: ["WebDl1080p"],
  created_at: 1700000000,
  cutoff: "WebDl1080p",
  id: 4,
  language: "any",
  media_type: "movies",
  name: "SD backup",
  preferred_order: ["WebDl1080p"],
  seeded: false,
  title_count: 0,
  upgrade_allowed: false,
};

function quality(profiles: QualityProfileView[]): void {
  server.use(http.get("/api/quality-profiles", () => HttpResponse.json(profiles)));
}

function renderGroup() {
  return renderWithProviders(
    <>
      <QualityProfilesGroup />
      <Toaster />
    </>,
  );
}

async function openMenu(user: UserEvent, menuLabel: string): Promise<void> {
  await user.click(await screen.findByRole("button", { name: menuLabel }));
}

async function editDialog(user: UserEvent, editLabel: string) {
  await user.click(await screen.findByRole("button", { name: editLabel }));
  return within(await screen.findByRole("dialog"));
}

describe("QualityProfilesGroup", () => {
  beforeEach(() => {
    stubDesktop();
  });

  it("draws a row per profile under the drawn heading with its count and Add profile", async () => {
    quality([HD_MOVIES, HD_TV, MUSIC_HQ]);
    renderGroup();

    await screen.findByText("High Quality");
    expect(screen.getByRole("heading", { name: "Profiles 3" })).toBeInTheDocument();
    expect(
      screen
        .getAllByRole("button", { name: /^Edit / })
        .map((edit) => edit.getAttribute("aria-label")),
    ).toEqual(["Edit HD English, Movies", "Edit HD English, Series", "Edit High Quality, Music"]);
    expect(screen.getByRole("button", { name: "Add profile" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
  });

  it("renders the music dialog against the audio ladder as togglable pills", async () => {
    const user = userEvent.setup();
    quality([MUSIC_HQ]);
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    // Allowed audio tiers → pressed toggles with the available treatment.
    const flac = dialog.getByRole("button", { name: "FLAC" });
    expect(flac).toHaveAttribute("aria-pressed", "true");
    expect(flac).toHaveClass("bg-status-available-soft");
    // A disallowed audio tier → an unpressed, muted toggle (still present, so it
    // can be selected).
    const aac = dialog.getByRole("button", { name: "AAC-256" });
    expect(aac).toHaveAttribute("aria-pressed", "false");
    expect(aac).toHaveClass("text-muted-on-fill");
    // No video-ladder tiers leak into the music dialog.
    expect(dialog.queryByText("Blu-ray 1080p")).toBeNull();
  });

  it("marks a selected tier with a check, not colour alone", async () => {
    const user = userEvent.setup();
    quality([MUSIC_HQ]);
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    const flac = dialog.getByRole("button", { name: "FLAC" });
    expect(flac.querySelector("svg.lucide-check")).not.toBeNull();
    const aac = dialog.getByRole("button", { name: "AAC-256" });
    expect(aac.querySelector("svg.lucide-check")).toBeNull();

    await user.click(aac);
    expect(aac).toHaveAttribute("aria-pressed", "true");
    expect(aac.querySelector("svg.lucide-check")).not.toBeNull();
  });

  it("shows no upgrade switch for a music profile, which no search upgrades", async () => {
    const user = userEvent.setup();
    quality([MUSIC_HQ]);
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    expect(dialog.queryByRole("switch", { name: "Allow upgrades" })).toBeNull();
    expect(dialog.getByRole("combobox", { name: "Upgrade until" })).toHaveAccessibleDescription(
      "Better copies replace worse ones when found; music has no upgrade search.",
    );
  });

  it("says what switching on upgrades does to a video profile's titles", async () => {
    const user = userEvent.setup();
    quality([HD_MOVIES]);
    renderGroup();
    const dialog = await editDialog(user, "Edit HD English, Movies");

    expect(dialog.getByRole("switch", { name: "Allow upgrades" })).toHaveAccessibleDescription(
      "Switched on, cider searches daily for a copy ranked higher, up to this quality, and deletes the file it replaces once the better copy is recorded.",
    );
  });

  it("saves MP3-V0 below every other music tier, as the last resort", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([MUSIC_HQ]);
    server.use(
      http.put("/api/quality-profiles/3", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...MUSIC_HQ, ...body });
      }),
    );
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    await user.click(dialog.getByRole("button", { name: "MP3-V0" }));
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Quality profile saved")).toBeInTheDocument();
    expect(body).toEqual({
      name: "High Quality",
      media_type: "music",
      allowed: ["Mp3_V0", "Vorbis_High", "Mp3_320", "Flac"],
      preferred_order: ["Flac", "Mp3_320", "Vorbis_High", "Mp3_V0"],
      upgrade_allowed: false,
      cutoff: "Flac",
      language: "any",
    });
  });

  it("toggling a tier and saving PUTs the full recomputed policy", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([HD_MOVIES]);
    server.use(
      http.put("/api/quality-profiles/1", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...HD_MOVIES, ...body });
      }),
    );
    renderGroup();
    const dialog = await editDialog(user, "Edit HD English, Movies");

    // Save is disabled until an edit dirties the form.
    expect(dialog.getByRole("button", { name: "Save changes" })).toBeDisabled();
    await user.click(dialog.getByRole("checkbox", { name: "WEB-DL 720p" }));
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Quality profile saved")).toBeInTheDocument();
    expect(body).not.toBeNull();
    // `allowed` is recomputed in ladder order; `preferred_order` best → worst.
    expect(body!.allowed).toEqual(["WebDl720p", "WebDl1080p", "BluRay1080p"]);
    expect(body!.preferred_order).toEqual(["BluRay1080p", "WebDl1080p", "WebDl720p"]);
    // Cutoff stayed selected, so it is unchanged; name and media_type are the profile's.
    expect(body!.cutoff).toBe("BluRay1080p");
    expect(body!.media_type).toBe("movies");
    expect(body!.name).toBe("HD English");
  });

  it("shows the release language select for a movies profile, pre-filled English for the seeded profile", async () => {
    const user = userEvent.setup();
    quality([HD_MOVIES]);
    renderGroup();
    const dialog = await editDialog(user, "Edit HD English, Movies");

    expect(dialog.getByRole("combobox", { name: "Language" })).toHaveTextContent(
      "English or original",
    );
  });

  it("hides the release language control for a music profile", async () => {
    const user = userEvent.setup();
    quality([MUSIC_HQ]);
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    expect(dialog.queryByRole("combobox", { name: "Language" })).toBeNull();
  });

  it("sends the chosen language in the PUT body", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([HD_TV]);
    server.use(
      http.put("/api/quality-profiles/2", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...HD_TV, ...body });
      }),
    );
    renderGroup();
    const dialog = await editDialog(user, "Edit HD English, Series");

    await user.click(dialog.getByRole("combobox", { name: "Language" }));
    await user.click(await screen.findByRole("option", { name: "Korean or original" }));
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Quality profile saved")).toBeInTheDocument();
    expect(body!.language).toBe("ko");
  });

  it("a music profile always sends any", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([HD_MOVIES, MUSIC_HQ]);
    server.use(
      http.post("/api/quality-profiles", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...MUSIC_HQ, ...body, id: 8, seeded: false });
      }),
    );
    renderGroup();
    await screen.findByText("High Quality");

    await user.click(screen.getByRole("button", { name: /Add profile/ }));
    const dialog = within(await screen.findByRole("dialog"));
    // The movies default carries English until the library changes.
    expect(dialog.getByRole("combobox", { name: "Language" })).toHaveTextContent(
      "English or original",
    );
    await user.type(dialog.getByLabelText("Name"), "Lossless");
    await user.click(dialog.getByRole("combobox", { name: "Library" }));
    await user.click(await screen.findByRole("option", { name: "Music" }));
    expect(dialog.queryByRole("combobox", { name: "Language" })).toBeNull();
    await user.click(dialog.getByRole("button", { name: "Create profile" }));

    expect(await screen.findByText("Quality profile created")).toBeInTheDocument();
    expect(body!.language).toBe("any");
  });

  it("a new tv profile takes the seeded tv profile's language", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([
      { ...HD_MOVIES, language: "any" },
      { ...HD_TV, language: "ja" },
    ]);
    server.use(
      http.post("/api/quality-profiles", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...HD_TV, ...body, id: 9, seeded: false });
      }),
    );
    renderGroup();
    await screen.findAllByText("HD English");

    await user.click(screen.getByRole("button", { name: /Add profile/ }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByRole("combobox", { name: "Language" })).toHaveTextContent("Any language");
    await user.type(dialog.getByLabelText("Name"), "Anime");
    await user.click(dialog.getByRole("combobox", { name: "Library" }));
    await user.click(await screen.findByRole("option", { name: "Series" }));
    expect(dialog.getByRole("combobox", { name: "Language" })).toHaveTextContent(
      "Japanese or original",
    );
    await user.click(dialog.getByRole("button", { name: "Create profile" }));

    expect(await screen.findByText("Quality profile created")).toBeInTheDocument();
    expect(body!.media_type).toBe("tv");
    expect(body!.language).toBe("ja");
  });

  it("editing only the cutoff of HD English sends language en", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([HD_MOVIES]);
    server.use(
      http.put("/api/quality-profiles/1", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...HD_MOVIES, ...body });
      }),
    );
    renderGroup();
    const dialog = await editDialog(user, "Edit HD English, Movies");

    await user.click(dialog.getByRole("combobox", { name: "Upgrade until" }));
    await user.click(await screen.findByRole("option", { name: "WEB-DL 1080p" }));
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Quality profile saved")).toBeInTheDocument();
    expect(body!.cutoff).toBe("WebDl1080p");
    expect(body!.language).toBe("en");
  });

  it("constrains the cutoff options to the currently-selected tiers", async () => {
    const user = userEvent.setup();
    quality([MUSIC_HQ]);
    renderGroup();
    const dialog = await editDialog(user, "Edit High Quality, Music");

    await user.click(dialog.getByRole("combobox", { name: "Upgrade until" }));
    // Only the three selected tiers are cutoff options, best → worst.
    expect(await screen.findByRole("option", { name: "FLAC" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "MP3-320" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Vorbis" })).toBeInTheDocument();
    // Unselected tiers are not cutoff-eligible.
    expect(screen.queryByRole("option", { name: "AAC-256" })).toBeNull();
    expect(screen.queryByRole("option", { name: "MP3-V0" })).toBeNull();
  });

  it("enables Delete on a non-seeded profile", async () => {
    const user = userEvent.setup();
    quality([SECOND_MOVIES]);
    renderGroup();
    await openMenu(user, "More for SD backup, Movies");

    expect(await screen.findByRole("menuitem", { name: "Delete" })).not.toHaveAttribute(
      "aria-disabled",
    );
  });

  it("opens the add dialog and POSTs a created profile", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    quality([HD_MOVIES]);
    server.use(
      http.post("/api/quality-profiles", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...SECOND_MOVIES, ...body, id: 7 });
      }),
    );
    renderGroup();
    await screen.findByText("HD English");

    await user.click(screen.getByRole("button", { name: /Add profile/ }));
    // The dialog opened with the movies ladder prefilled from the seeded row.
    await screen.findByRole("dialog");
    await user.type(screen.getByLabelText("Name"), "4K remux");
    await user.click(screen.getByRole("button", { name: "Create profile" }));

    expect(await screen.findByText("Quality profile created")).toBeInTheDocument();
    expect(body).not.toBeNull();
    expect(body!.name).toBe("4K remux");
    expect(body!.media_type).toBe("movies");
    // Prefilled from HD English: allowed ladder-ordered, preferred best → worst.
    expect(body!.allowed).toEqual(["WebDl1080p", "BluRay1080p"]);
    expect(body!.preferred_order).toEqual(["BluRay1080p", "WebDl1080p"]);
    expect(body!.cutoff).toBe("BluRay1080p");
  });

  it("creates a music profile from the audio ladder once Music is chosen", async () => {
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    let release = () => {};
    quality([HD_MOVIES, MUSIC_HQ]);
    server.use(
      http.post("/api/quality-profiles", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        await new Promise<void>((resolve) => {
          release = resolve;
        });
        return HttpResponse.json({ ...MUSIC_HQ, ...body, id: 8, seeded: false });
      }),
    );
    renderGroup();
    await screen.findByText("High Quality");

    await user.click(screen.getByRole("button", { name: /Add profile/ }));
    const dialog = within(await screen.findByRole("dialog"));
    await user.type(dialog.getByLabelText("Name"), "Lossless");
    await user.click(dialog.getByRole("combobox", { name: "Library" }));
    await user.click(await screen.findByRole("option", { name: "Music" }));

    // The policy is re-prefilled from the seeded music profile, on the audio ladder.
    expect(dialog.getByRole("button", { name: "FLAC" })).toHaveAttribute("aria-pressed", "true");
    expect(dialog.getByRole("button", { name: "AAC-256" })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
    expect(dialog.queryByRole("checkbox", { name: "Blu-ray 1080p" })).toBeNull();
    expect(dialog.getByRole("combobox", { name: "Upgrade until" })).toHaveTextContent("FLAC");

    await user.click(dialog.getByRole("button", { name: "Create profile" }));
    expect(await dialog.findByRole("button", { name: "Creating…" })).toBeDisabled();
    release();

    expect(await screen.findByText("Quality profile created")).toBeInTheDocument();
    expect(body).toEqual({
      name: "Lossless",
      media_type: "music",
      allowed: ["Vorbis_High", "Mp3_320", "Flac"],
      preferred_order: ["Flac", "Mp3_320", "Vorbis_High"],
      upgrade_allowed: false,
      cutoff: "Flac",
      language: "any",
    });
  });

  it("asks before Cancel discards a dirty add dialog", async () => {
    const user = userEvent.setup();
    quality([HD_MOVIES]);
    renderGroup();
    await screen.findByText("HD English");

    await user.click(screen.getByRole("button", { name: /Add profile/ }));
    const dialog = within(await screen.findByRole("dialog"));
    await user.type(dialog.getByLabelText("Name"), "4K remux");
    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("deletes a profile only after the confirm, then focuses Add profile", async () => {
    const user = userEvent.setup();
    let profiles = [HD_MOVIES, SECOND_MOVIES];
    let listLoads = 0;
    const deletes: string[] = [];
    server.use(
      http.get("/api/quality-profiles", () => {
        listLoads += 1;
        return HttpResponse.json(profiles);
      }),
      http.delete("/api/quality-profiles/:id", ({ params }) => {
        deletes.push(String(params.id));
        profiles = [HD_MOVIES];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderGroup();

    await openMenu(user, "More for SD backup, Movies");
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete “SD backup”?" })).getByRole(
        "button",
        { name: "Cancel" },
      ),
    );
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "More for SD backup, Movies" })).toHaveFocus(),
    );

    await openMenu(user, "More for SD backup, Movies");
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog", { name: "Delete “SD backup”?" }));
    expect(deletes).toEqual([]);
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    expect(await screen.findByText("Quality profile deleted")).toBeInTheDocument();
    expect(deletes).toEqual(["4"]);
    await waitFor(() => expect(screen.queryByText("SD backup")).not.toBeInTheDocument());
    expect(screen.getByRole("button", { name: /Add profile/ })).toHaveFocus();
    // The initial load and the refresh after the delete; the cancel sent nothing.
    expect(listLoads).toBe(2);
  });

  it("shows the 409 message inside the delete confirm for a referenced profile", async () => {
    const user = userEvent.setup();
    quality([SECOND_MOVIES]);
    server.use(
      http.delete("/api/quality-profiles/4", () =>
        apiError(409, "conflict", "quality profile 4 is in use by 3 movies, 1 series"),
      ),
    );
    renderGroup();

    await openMenu(user, "More for SD backup, Movies");
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog"));
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    // The refusal stays next to what it refuses, and the row stays.
    expect(await confirm.findByRole("alert")).toHaveTextContent(/in use by 3 movies, 1 series/);
    await user.click(confirm.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.getByText("SD backup")).toBeInTheDocument();
  });

  it("fails visibly for a profile whose tiers fall outside its media ladder", async () => {
    const user = userEvent.setup();
    const broken: QualityProfileView = {
      allowed: ["BluRay1080p"],
      created_at: 1700000000,
      cutoff: "BluRay1080p",
      id: 9,
      language: "any",
      media_type: "music",
      name: "Broken",
      preferred_order: ["BluRay1080p"],
      seeded: false,
      title_count: 0,
      upgrade_allowed: true,
    };
    quality([broken]);
    renderGroup();
    await screen.findByText("Broken");

    expect(screen.getByText(/names quality tiers outside the Music ladder/)).toBeInTheDocument();
    expect(screen.getByText("Can't edit")).toHaveClass("text-status-failed");
    // No editor opens for an unrepresentable profile.
    expect(screen.getByRole("button", { name: "Edit Broken, Music" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "More for Broken, Music" }));
    expect(await screen.findByRole("menuitem", { name: "Delete" })).toBeInTheDocument();
    expect(screen.queryByText("Blu-ray 1080p")).toBeNull();
  });

  it("surfaces a quality-profile load error", async () => {
    server.use(http.get("/api/quality-profiles", () => apiError(500, "db", "db down")));
    renderWithProviders(<QualityProfilesGroup />);
    expect(await screen.findByText("db down")).toBeInTheDocument();
  });
});
