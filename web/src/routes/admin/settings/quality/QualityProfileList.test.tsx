import { useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { QualityProfileRequest, QualityProfileView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { QUALITY_PROFILES_MOCKUP } from "@/test/quality-servers";
import { QualityProfileList } from "@/routes/admin/settings/quality/QualityProfileList";
import { apiError } from "@/test/fixtures";

function profile(overrides: Partial<QualityProfileView> & { id: number }): QualityProfileView {
  return {
    allowed: ["WebDl1080p", "BluRay1080p"],
    created_at: 1700000000,
    cutoff: "BluRay1080p",
    language: "any",
    media_type: "movies",
    name: "HD English",
    preferred_order: ["BluRay1080p", "WebDl1080p"],
    seeded: false,
    title_count: 0,
    upgrade_allowed: true,
    ...overrides,
  };
}

const MP3_V0_ONLY = profile({
  id: 7,
  name: "Anything",
  media_type: "music",
  allowed: ["Mp3_V0"],
  preferred_order: ["Mp3_V0"],
  cutoff: "Mp3_V0",
  upgrade_allowed: false,
});

const MOVIES = profile({ id: 1, seeded: true });
const TV = profile({ id: 2, media_type: "tv", seeded: true });
const FOUR_K = profile({
  id: 4,
  name: "4K",
  allowed: ["WebDl2160p", "BluRay2160p"],
  preferred_order: ["BluRay2160p", "WebDl2160p"],
  cutoff: "BluRay2160p",
  upgrade_allowed: false,
});

function Harness({ profiles }: { profiles: QualityProfileView[] }) {
  const afterDelete = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button ref={afterDelete} type="button">
        Add profile
      </button>
      <QualityProfileList profiles={profiles} focusAfterDelete={afterDelete} />
      <Toaster />
    </>
  );
}

function renderList(profiles: QualityProfileView[]) {
  return renderWithProviders(<Harness profiles={profiles} />);
}

async function openEdit(user: UserEvent, editLabel: string): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: editLabel }));
  return screen.findByRole("dialog");
}

// The grid's boxes in reading order, each "label:checked".
function gridBoxes(dialog: HTMLElement): string[] {
  return within(dialog)
    .getAllByRole("checkbox")
    .map((box) => [box.getAttribute("aria-label"), box.getAttribute("aria-checked")].join(":"));
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("QualityProfileList from lg", () => {
  it("draws one row per profile, movies then series then music: its library, one line, its titles and Edit", () => {
    stubDesktop();
    const [hd, hdTv, music] = QUALITY_PROFILES_MOCKUP;
    renderList([music!, hd!, FOUR_K, hdTv!]);

    const rows = screen.getAllByRole("button", { name: /^Edit / }).map((edit) => {
      const row = edit.closest("[data-slot=settings-row]") as HTMLElement;
      return row.textContent;
    });
    expect(rows).toEqual([
      "HD English Movies 720p–1080p · upgrades until WEB-DL 1080p · English or original23 moviesEdit",
      "4K Movies 2160p only · no upgrades · any languageUnusedEdit",
      "HD English Series 720p–1080p · upgrades until WEB-DL 1080p · English or original43 seriesEdit",
      "High Quality Music FLAC, then MP3-320 · MP3-V0 as a last resort409 artistsEdit",
    ]);
    expect(screen.queryByText("Preferred, best first")).toBeNull();
  });

  it("offers Delete only on a profile cider did not seed", () => {
    stubDesktop();
    renderList([MOVIES, profile({ id: 5, name: "Keep" })]);

    expect(screen.queryByRole("button", { name: "More for HD English, Movies" })).toBeNull();
    expect(screen.getByRole("button", { name: "More for Keep, Movies" })).toBeInTheDocument();
  });

  it("names a music profile ranking only MP3-V0 as that alone, with no last-resort tail", () => {
    stubDesktop();
    renderList([MP3_V0_ONLY]);

    expect(screen.getByText("MP3-V0 only")).toBeInTheDocument();
  });

  it("lays the video tiers out as resolution by source, with a box for Unknown and SDTV", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([
      profile({
        id: 6,
        name: "Anything",
        allowed: ["Unknown", "Sdtv", "WebDl720p", "BluRay1080p"],
        preferred_order: ["BluRay1080p", "WebDl720p", "Sdtv", "Unknown"],
      }),
    ]);

    const dialog = await openEdit(user, "Edit Anything, Movies");

    expect(gridBoxes(dialog)).toEqual([
      "Blu-ray 2160p:false",
      "WEB-DL 2160p:false",
      "2160p (unknown source):false",
      "Blu-ray 1080p:true",
      "WEB-DL 1080p:false",
      "1080p (unknown source):false",
      "Blu-ray 720p:false",
      "WEB-DL 720p:true",
      "720p (unknown source):false",
      "Blu-ray 480p:false",
      "WEB-DL 480p:false",
      "Unknown:true",
      "SDTV:true",
    ]);
    expect(within(dialog).getByText("Releases outside these are skipped.")).toBeInTheDocument();
  });

  it("saves a profile allowing Unknown and SDTV with the same tiers it was opened with", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    const anything = profile({
      id: 6,
      name: "Anything",
      allowed: ["Unknown", "Sdtv", "WebDl720p", "BluRay1080p"],
      preferred_order: ["BluRay1080p", "WebDl720p", "Sdtv", "Unknown"],
    });
    server.use(
      http.put("/api/quality-profiles/6", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...anything, ...body });
      }),
    );
    renderList([anything]);

    const dialog = await openEdit(user, "Edit Anything, Movies");
    await user.click(within(dialog).getByRole("checkbox", { name: "SDTV" }));
    await user.click(within(dialog).getByRole("checkbox", { name: "SDTV" }));
    await user.type(within(dialog).getByLabelText("Name"), " too");
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toEqual({
      name: "Anything too",
      media_type: "movies",
      allowed: ["Unknown", "Sdtv", "WebDl720p", "BluRay1080p"],
      preferred_order: ["BluRay1080p", "WebDl720p", "Sdtv", "Unknown"],
      upgrade_allowed: true,
      cutoff: "BluRay1080p",
      language: "any",
    });
  });

  it("puts the upgrade stop and its switch on one line", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");

    const until = within(dialog).getByRole("combobox", { name: "Upgrade until" });
    expect(until).toHaveTextContent("Blu-ray 1080p");
    const line = until.closest("[data-slot=upgrade-line]") as HTMLElement;
    expect(within(line).getByRole("switch", { name: "Allow upgrades" })).toBeChecked();
    expect(within(dialog).getByText("Movies profile")).toBeInTheDocument();
    expect(within(dialog).queryByLabelText("Library")).toBeNull();
  });

  it("renames a profile with a PUT of the full request", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let body: QualityProfileRequest | null = null;
    server.use(
      http.put("/api/quality-profiles/1", async ({ request }) => {
        body = (await request.json()) as QualityProfileRequest;
        return HttpResponse.json({ ...MOVIES, ...body });
      }),
    );
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");
    const name = within(dialog).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "  Cinema 1080p ");
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Quality profile saved")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(body).toEqual({
      name: "Cinema 1080p",
      media_type: "movies",
      allowed: ["WebDl1080p", "BluRay1080p"],
      preferred_order: ["BluRay1080p", "WebDl1080p"],
      cutoff: "BluRay1080p",
      upgrade_allowed: true,
      language: "any",
    });
  });

  it("requires a name when renaming", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");
    await user.clear(within(dialog).getByLabelText("Name"));
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));

    expect(await within(dialog).findByText("Required")).toBeInTheDocument();
    expect(within(dialog).getByLabelText("Name")).toHaveAccessibleDescription("Required");
  });

  it("labels the save button as pending while the PUT is in flight", async () => {
    stubDesktop();
    const user = userEvent.setup();
    let release = () => {};
    server.use(
      http.put("/api/quality-profiles/1", async () => {
        await new Promise<void>((resolve) => {
          release = resolve;
        });
        return HttpResponse.json(MOVIES);
      }),
    );
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");
    await user.click(within(dialog).getByRole("checkbox", { name: "WEB-DL 720p" }));
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));

    expect(await within(dialog).findByRole("button", { name: "Saving…" })).toBeDisabled();
    release();
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("asks before Esc or Cancel discards a dirty edit", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");
    await user.click(within(dialog).getByRole("checkbox", { name: "WEB-DL 720p" }));

    await user.keyboard("{Escape}");
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(within(dialog).getByRole("checkbox", { name: "WEB-DL 720p" })).toBeChecked();

    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("closes a clean edit dialog at once", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([MOVIES]);

    await openEdit(user, "Edit HD English, Movies");
    await user.keyboard("{Escape}");

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByText("Discard changes?")).toBeNull();
  });

  it("shows a failed save inside the dialog and keeps it open", async () => {
    stubDesktop();
    const user = userEvent.setup();
    server.use(
      http.put("/api/quality-profiles/1", () =>
        apiError(400, "validation", "cutoff must be one of the allowed tiers"),
      ),
    );
    renderList([MOVIES]);

    const dialog = await openEdit(user, "Edit HD English, Movies");
    await user.click(within(dialog).getByRole("checkbox", { name: "WEB-DL 720p" }));
    await user.click(within(dialog).getByRole("button", { name: "Save changes" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "cutoff must be one of the allowed tiers",
    );
    expect(screen.getByRole("dialog")).toBe(dialog);
  });

  it("returns focus to Edit when the edit dialog closes", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderList([MOVIES]);

    await openEdit(user, "Edit HD English, Movies");
    await user.keyboard("{Escape}");

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Edit HD English, Movies" })).toHaveFocus(),
    );
  });
});

describe("QualityProfileList on the phone", () => {
  it("is one row per profile naming its library and range, which opens its editor", async () => {
    const user = userEvent.setup();
    const [hd, , music] = QUALITY_PROFILES_MOCKUP;
    renderList([hd!, FOUR_K, TV, music!]);

    expect(screen.getAllByRole("button").map((row) => row.textContent)).toEqual([
      "Add profile",
      "HD English Movies · 720p–1080p",
      "4K Movies · 2160p only",
      "HD English Series · 1080p only",
      "High Quality Music · FLAC, then MP3-320",
    ]);

    await user.click(screen.getByRole("button", { name: "4K Movies · 2160p only" }));
    expect(await screen.findByRole("dialog", { name: "Edit 4K" })).toBeInTheDocument();
  });

  it("keeps Delete in a menu on a row whose profile it cannot edit", async () => {
    const user = userEvent.setup();
    const deleted = vi.fn();
    server.use(
      http.delete("/api/quality-profiles/:id", ({ params }) => {
        deleted(params.id);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderList([profile({ id: 9, name: "Odd", allowed: ["Mp3_320"], cutoff: "Mp3_320" })]);

    await user.click(screen.getByRole("button", { name: "More for Odd, Movies" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete “Odd”?" });
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(deleted).toHaveBeenCalledWith("9"));
  });

  it("names a music profile ranking only MP3-V0 as that alone", () => {
    renderList([MP3_V0_ONLY]);

    expect(screen.getByText("Music · MP3-V0 only")).toBeInTheDocument();
  });

  it("deletes a profile cider did not seed from its editor, and offers no Delete on a seeded one", async () => {
    const user = userEvent.setup();
    const deleted = vi.fn();
    server.use(
      http.delete("/api/quality-profiles/:id", ({ params }) => {
        deleted(params.id);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const [hd] = QUALITY_PROFILES_MOCKUP;
    renderList([hd!, FOUR_K]);

    await user.click(screen.getByRole("button", { name: "HD English Movies · 720p–1080p" }));
    const seeded = await screen.findByRole("dialog", { name: "Edit HD English" });
    expect(within(seeded).queryByRole("button", { name: "Delete" })).not.toBeInTheDocument();
    await user.click(within(seeded).getByRole("button", { name: "Cancel" }));

    await user.click(screen.getByRole("button", { name: "4K Movies · 2160p only" }));
    const editor = await screen.findByRole("dialog", { name: "Edit 4K" });
    await user.click(within(editor).getByRole("button", { name: "Delete" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete “4K”?" });
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(deleted).toHaveBeenCalledWith("4"));
  });
});
