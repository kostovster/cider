import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";
import type { QueryClient } from "@tanstack/react-query";

import type {
  AlbumDetailView,
  ManualImportDownloadView,
  ManualImportFileView,
  ManualImportRequest,
  ManualImportResultView,
} from "@/lib/api";
import { ManualImportDialog } from "@/components/blocks/manual-import-dialog";
import { importSummary } from "@/components/blocks/manual-import-schema";
import { createAppQueryClient } from "@/lib/queryClient";
import { queryKeys } from "@/lib/queryKeys";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { apiError, makeAlbum, makeAlbumDetail, makeTrackView } from "@/test/fixtures";
import {
  makeManualImportAlbum,
  makeManualImportDownloads,
  makeManualImportFiles,
} from "@/test/mockups/manual-import";

const NOW = new Date(2026, 9, 3, 12, 0);
const unix = (day: number) => Math.floor(new Date(2026, 9, day, 12).getTime() / 1000);

const ARTIST_ID = 7;

const ANIMALS = makeAlbumDetail({
  album: makeAlbum({ id: 5, artist_id: ARTIST_ID, title: "Animals" }),
  artist_id: ARTIST_ID,
  artist_name: "Pink Floyd",
  tracks: [
    makeTrackView({ id: 31, number: 1, title: "Pigs on the Wing 1", has_file: false }),
    makeTrackView({ id: 32, number: 2, title: "Dogs", has_file: false }),
    makeTrackView({ id: 33, number: 3, title: "Sheep", has_file: true }),
  ],
});

const REFUSED: ManualImportDownloadView = {
  grab_id: 9,
  release_title: "Pink Floyd - Animals (Instrumentals)",
  client: "slskd",
  grabbed_at: unix(2),
  file_count: 2,
  size_bytes: 4_096,
};

const SEEDING: ManualImportDownloadView = {
  grab_id: 4,
  release_title: "Pink Floyd - Animals",
  client: "qBittorrent",
  grabbed_at: unix(1),
  file_count: 2,
  size_bytes: 4_096,
};

function file(overrides: Partial<ManualImportFileView>): ManualImportFileView {
  return {
    index: 0,
    token: "token-0",
    name: "01 Pigs on the Wing 1.flac",
    size_bytes: 2_048,
    title: "Pigs on the Wing 1",
    disc: 1,
    track: 1,
    placement: { kind: "fills", track_id: 31, by: "number" },
    ...overrides,
  };
}

const FILES = [
  file({}),
  file({
    index: 1,
    token: "token-1",
    name: "02 Dogs (Instrumental).flac",
    title: "Dogs (Instrumental)",
    track: 2,
    placement: { kind: "unplaced", reason: "title_disagrees" },
  }),
];

const IMPORT = /^Import \d+ files?$/;

function stubAlbum(album: AlbumDetailView) {
  server.use(http.get(`/api/albums/${album.album.id}`, () => HttpResponse.json(album)));
}

function stubDownloads(downloads: ManualImportDownloadView[], albumId = 5) {
  server.use(http.get(`/api/albums/${albumId}/manual-import`, () => HttpResponse.json(downloads)));
}

function stubFiles(files: ManualImportFileView[], albumId = 5, grabId = 9) {
  server.use(
    http.get(`/api/albums/${albumId}/manual-import/${grabId}`, () => HttpResponse.json(files)),
  );
}

function stubImport(
  respond: (body: ManualImportRequest) => Response | ManualImportResultView[],
  albumId = 5,
  grabId = 9,
): { bodies: ManualImportRequest[] } {
  const seen = { bodies: [] as ManualImportRequest[] };
  server.use(
    http.post(`/api/albums/${albumId}/manual-import/${grabId}`, async ({ request }) => {
      const body = (await request.json()) as ManualImportRequest;
      seen.bodies.push(body);
      const answer = respond(body);
      return answer instanceof Response ? answer : HttpResponse.json(answer);
    }),
  );
  return seen;
}

const CHANGED_TEXT =
  "The files in this download changed since they were listed. The list below has been refreshed; check the mapping and import again.";

function renderDialog({
  onClose = vi.fn(),
  queryClient = createAppQueryClient(),
  albumId = 5,
}: {
  onClose?: () => void;
  queryClient?: QueryClient;
  albumId?: number;
} = {}) {
  renderWithProviders(
    <>
      <ManualImportDialog albumId={albumId} onClose={onClose} />
      <Toaster />
    </>,
    ["/"],
    { queryClient },
  );
  return onClose;
}

function imported(body: ManualImportRequest): ManualImportResultView[] {
  return body.files.map((mapped) => ({
    index: mapped.index,
    track_id: mapped.track_id,
    outcome: "imported" as const,
  }));
}

async function openRefusedDownload(user: ReturnType<typeof userEvent.setup>) {
  await user.click(
    await screen.findByRole("button", { name: /Pink Floyd - Animals \(Instrumentals\)/ }),
  );
  return screen.findByRole("combobox", { name: "02 Dogs (Instrumental).flac" });
}

describe("ManualImportDialog, the R3-06 download", () => {
  const ALBUM = makeManualImportAlbum();
  const ALBUM_ID = ALBUM.album.id;
  const DOWNLOADS = makeManualImportDownloads(NOW);
  const GRAB = DOWNLOADS[0]?.grab_id ?? -1;
  const FILES_48 = makeManualImportFiles();

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(NOW);
    stubDesktop();
    stubAlbum(ALBUM);
    stubDownloads(DOWNLOADS, ALBUM_ID);
    stubFiles(FILES_48, ALBUM_ID, GRAB);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  const fileNamed = (name: string) => FILES_48.find((listed) => listed.name === name);

  it("lists each download with its client, file count, size and the day it was grabbed", async () => {
    renderDialog({ albumId: ALBUM_ID });

    const dialog = await screen.findByRole("dialog", { name: "Import files by hand" });
    expect(dialog, "no control is marked when it opens").toHaveFocus();
    await vi.waitFor(() =>
      expect(dialog).toHaveAccessibleDescription("In the Møde · Roni Size / Reprazent"),
    );
    const first = await within(dialog).findByRole("button", { name: /^In the Møde/ });
    expect(first).toHaveTextContent("slskd · 48 files · 1.6 GB");
    expect(first).toHaveTextContent("Grabbed 28 Sep");
    expect(within(dialog).getByRole("button", { name: /^\(2000\) In the Møde/ })).toHaveTextContent(
      "slskd · 16 files · 518 MBGrabbed 30 Sep",
    );
    expect(
      within(dialog).getByText(
        "Downloads an album grab brought for In the Møde. Pick one to map its files onto the album's tracks.",
      ),
    ).toBeInTheDocument();
  });

  it("groups the files by outcome, the title match and the first copy picked", async () => {
    const user = userEvent.setup();
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));

    const dialog = await screen.findByRole("dialog", { name: "Map files to tracks" });
    expect(await within(dialog).findByText("Fills a missing track")).toHaveTextContent(
      "Fills a missing track · 2",
    );
    const snapshot = within(dialog).getByRole("region", { name: "Track 17, Snapshot" });
    expect(snapshot).toHaveTextContent("Snapshot4:22Matched by title");
    expect(snapshot).toHaveTextContent(
      "Tagged track 15; the album's track 15 is Centre of the Storm.",
    );
    expect(snapshot).toHaveTextContent("3 files match this track. One is imported; pick which.");
    const choices = within(snapshot).getAllByRole("radio");
    expect(choices.map((choice) => choice.textContent)).toEqual([
      "15 Roni Size & Reprazent - Snapshot.flac30.7 MB",
      "15 Roni Size & Reprazent - Snapshot_63929208481521332.flac30.7 MB",
      "Roni Size + Reprazent - In the Møde - 15 - Snapshot.flac32.4 MB",
      "Leave track 17 empty",
    ]);
    expect(choices[0]).toBeChecked();
    expect(
      within(dialog).getByRole("region", { name: "Track 18, Play the Game" }),
    ).toHaveTextContent("Tagged track 16; the album's track 16 is Idi Banashapan.");

    expect(within(dialog).getByText("Already have a file")).toHaveTextContent(
      "Already have a file · 42 files",
    );
    const kept = within(dialog).getAllByRole("listitem");
    expect(kept.map((row) => row.textContent)).toEqual([
      "1 to 13Railing, Part 2 … Dirty Beats · 39 files, 3 of eachKeeps its file",
      "15Centre of the Storm · 3 filesKeeps its file",
    ]);
    expect(within(dialog).getByText(/these 42 files are not imported/)).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Import 2 files" })).toBeEnabled();
  });

  it("imports the picked copy, leaves a track empty on request and counts what lands", async () => {
    const user = userEvent.setup();
    const seen = stubImport(imported, ALBUM_ID, GRAB);
    const onClose = renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));
    const snapshot = await screen.findByRole("region", { name: "Track 17, Snapshot" });
    await user.click(within(snapshot).getByRole("radio", { name: /In the Møde - 15 - Snapshot/ }));
    const game = screen.getByRole("region", { name: "Track 18, Play the Game" });
    await user.click(within(game).getByRole("radio", { name: "Leave track 18 empty" }));
    await user.click(screen.getByRole("button", { name: "Import 1 file" }));

    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    const third = fileNamed("Roni Size + Reprazent - In the Møde - 15 - Snapshot.flac");
    expect(seen.bodies).toEqual([
      { files: [{ index: third?.index, token: third?.token, track_id: 5017 }] },
    ]);
    expect(await screen.findByText("Imported 1 file.")).toBeInTheDocument();
  });

  it("disables the import when every track is left empty", async () => {
    const user = userEvent.setup();
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));
    for (const track of ["17", "18"]) {
      await user.click(await screen.findByRole("radio", { name: `Leave track ${track} empty` }));
    }

    expect(screen.getByRole("button", { name: "Import 0 files" })).toBeDisabled();
  });

  it("shows each kept file on Show files", async () => {
    const user = userEvent.setup();
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));
    const show = await screen.findByRole("button", { name: "Show files" });
    await user.click(show);

    expect(show).toHaveAttribute("aria-expanded", "true");
    expect(show).toHaveTextContent("Hide files");
    const rows = screen.getAllByRole("listitem");
    expect(rows).toHaveLength(42);
    expect(rows[0]).toHaveTextContent("101 Roni Size & Reprazent - Railing, Part 2.flac33.1 MB");
  });

  it("opens a download's files from the list, with the way back to the list", async () => {
    const user = userEvent.setup();
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));

    const dialog = await screen.findByRole("dialog", { name: "Map files to tracks" });
    expect(
      await within(dialog).findByRole("region", { name: "Track 17, Snapshot" }),
    ).toBeInTheDocument();
    expect(within(dialog).getByText("slskd · 48 files")).toBeInTheDocument();
    expect(within(dialog).getByText("48 files · 2 tracks to fill")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^\(2000\) In the Møde/ })).not.toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Downloads" }));

    expect(
      await screen.findByRole("button", { name: /^\(2000\) In the Møde/ }),
    ).toBeInTheDocument();
  });

  it("is a task sheet on the phone, Back in its bar and the import in its action bar", async () => {
    vi.unstubAllGlobals();
    const user = userEvent.setup();
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));

    const dialog = await screen.findByRole("dialog", { name: "Map files to tracks" });
    expect(
      await within(dialog).findByRole("button", { name: "Import 2 files" }),
    ).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: "Downloads" })).not.toBeInTheDocument();
    expect(within(dialog).queryByText("48 files · 2 tracks to fill")).not.toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Back" }));
    const pick = await screen.findByRole("dialog", { name: "Import files by hand" });
    expect(within(pick).getByText("Roni Size / Reprazent")).toBeInTheDocument();
    expect(within(pick).getByRole("button", { name: "Cancel" })).toBeInTheDocument();
  });

  it("shows a failed import inside the dialog and raises no toast", async () => {
    const user = userEvent.setup();
    stubImport(() => apiError(500, "internal", "importing a file failed"), ALBUM_ID, GRAB);
    renderDialog({ albumId: ALBUM_ID });

    await user.click(await screen.findByRole("button", { name: /^In the Møde/ }));
    await user.click(await screen.findByRole("button", { name: "Import 2 files" }));

    const dialog = screen.getByRole("dialog", { name: "Map files to tracks" });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("importing a file failed");
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });
});

describe("ManualImportDialog", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(NOW);
    stubAlbum(ANIMALS);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("names each download by the day it was grabbed", async () => {
    stubDownloads([REFUSED, SEEDING]);
    renderDialog();

    const dialog = await screen.findByRole("dialog", { name: "Import files by hand" });
    const seeding = (await within(dialog).findByText("Pink Floyd - Animals")).closest("button");
    expect(seeding).toHaveTextContent("qBittorrent · 2 files · 4.1 KBGrabbed 1 Oct");
  });

  it("says when no download of the album is on a client, and promises no keep", async () => {
    stubDownloads([]);
    renderDialog();

    expect(
      await screen.findByText(/No download of this album is on a download client right now/),
    ).toHaveTextContent(
      "No download of this album is on a download client right now. Cider removes a download it refused as soon as it gives up on it.",
    );
  });

  it("pre-fills the matcher's track and says why it refused a file", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    renderDialog();

    const refused = await openRefusedDownload(user);

    expect(refused).toHaveTextContent("Don't import");
    const pigs = screen.getByRole("region", { name: "Track 1, Pigs on the Wing 1" });
    expect(pigs).toHaveTextContent("Matched by track number");
    expect(within(pigs).getByRole("radio", { name: /01 Pigs on the Wing 1\.flac/ })).toBeChecked();
    expect(screen.getByText("Not matched")).toHaveTextContent("Not matched · 1 file");
    expect(
      screen.getByText(
        "Cider didn't match this file: its title doesn't match the track at its disc and number.",
      ),
    ).toBeInTheDocument();
  });

  it("numbers the tracks of an album on disc 2 alone without the disc, as the album page does", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubAlbum({
      ...ANIMALS,
      tracks: ANIMALS.tracks.map((track) => ({ ...track, disc_number: 2 })),
    });
    renderDialog();

    await openRefusedDownload(user);

    expect(screen.getByRole("region", { name: "Track 1, Pigs on the Wing 1" })).toBeInTheDocument();
  });

  it("numbers the tracks of discs 0 and 1 by disc, as the album page does", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubAlbum({
      ...ANIMALS,
      tracks: ANIMALS.tracks.map((track, i) => ({ ...track, disc_number: i === 0 ? 0 : 1 })),
    });
    renderDialog();

    await openRefusedDownload(user);

    expect(
      screen.getByRole("region", { name: "Track 0-1, Pigs on the Wing 1" }),
    ).toBeInTheDocument();
  });

  it("imports the mapped files and sends only those", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    const seen = stubImport(imported);
    const onClose = renderDialog();

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    await user.click(screen.getByRole("button", { name: "Import 2 files" }));

    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(seen.bodies).toEqual([
      {
        files: [
          { index: 0, token: "token-0", track_id: 31 },
          { index: 1, token: "token-1", track_id: 32 },
        ],
      },
    ]);
  });

  it("refuses an import with two files on one track", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    const seen = stubImport(() => []);
    renderDialog();

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "1. Pigs on the Wing 1" }));
    await user.click(screen.getByRole("button", { name: "Import 2 files" }));

    expect(
      await screen.findByText(
        "Two files are set to the same track. Choose a different track for one of them.",
      ),
    ).toBeInTheDocument();
    expect(seen.bodies).toEqual([]);
  });

  it("says the files changed and were listed again on a 409", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubImport(() =>
      HttpResponse.json(
        { error: "the download's files changed since they were listed; list them again" },
        { status: 409 },
      ),
    );
    renderDialog();

    await openRefusedDownload(user);
    await user.click(screen.getByRole("button", { name: IMPORT }));

    expect(await screen.findByText(CHANGED_TEXT)).toBeInTheDocument();
  });

  it("lists the files afresh in place after they changed, so the next import sends their new tokens", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    let attempts = 0;
    const seen = stubImport((body) => {
      attempts += 1;
      return attempts === 1
        ? HttpResponse.json(
            { error: "the download's files changed since they were listed; list them again" },
            { status: 409 },
          )
        : imported(body);
    });
    const onClose = renderDialog();

    const changed = await openRefusedDownload(user);
    stubFiles(FILES.map((listed) => ({ ...listed, token: `${listed.token}-fresh` })));
    await user.click(changed);
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    await user.click(screen.getByRole("button", { name: IMPORT }));
    await screen.findByText(CHANGED_TEXT);
    const relisted = screen.getByRole("combobox", { name: "02 Dogs (Instrumental).flac" });
    expect(relisted).toHaveTextContent("Don't import");
    expect(screen.getByRole("button", { name: "Back" })).toBeInTheDocument();
    await user.click(relisted);
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    await user.click(screen.getByRole("button", { name: IMPORT }));

    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(seen.bodies.map((body) => body.files.map((mapped) => mapped.token))).toEqual([
      ["token-0", "token-1"],
      ["token-0-fresh", "token-1-fresh"],
    ]);
  });

  it("refreshes the artist and the Downloads reads once files land", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubImport(imported);
    const queryClient = createAppQueryClient();
    const read = [
      queryKeys.artist(ARTIST_ID),
      queryKeys.downloads(),
      queryKeys.activity("imported"),
    ];
    for (const queryKey of read) {
      queryClient.setQueryData(queryKey, {});
    }
    const onClose = renderDialog({ queryClient });

    await openRefusedDownload(user);
    await user.click(screen.getByRole("button", { name: IMPORT }));

    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(read.map((queryKey) => queryClient.getQueryState(queryKey)?.isInvalidated)).toEqual([
      true,
      true,
      true,
    ]);
  });

  it("refreshes the album and lists the files afresh when an import fails part way", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubImport(() => apiError(500, "internal", "importing a file failed"));
    let albumReads = 0;
    server.use(
      http.get("/api/albums/5", () => {
        albumReads += 1;
        return HttpResponse.json(ANIMALS);
      }),
    );
    const queryClient = createAppQueryClient();
    queryClient.setQueryData(queryKeys.artist(ARTIST_ID), { id: ARTIST_ID });
    queryClient.setQueryData(queryKeys.albumFiles(5), []);
    renderDialog({ queryClient });

    await openRefusedDownload(user);
    stubFiles([file({ name: "01 Pigs on the Wing 1 (relisted).flac" })]);
    await user.click(screen.getByRole("button", { name: IMPORT }));
    expect(await screen.findByText("importing a file failed")).toBeInTheDocument();

    for (const queryKey of [queryKeys.artist(ARTIST_ID), queryKeys.albumFiles(5)]) {
      expect(queryClient.getQueryState(queryKey)?.isInvalidated).toBe(true);
    }
    expect(albumReads, "the open album is read again").toBe(2);
    await user.click(screen.getByRole("button", { name: "Back" }));
    await user.click(
      await screen.findByRole("button", { name: /Pink Floyd - Animals \(Instrumentals\)/ }),
    );
    expect(
      await screen.findByRole("radio", { name: /01 Pigs on the Wing 1 \(relisted\)\.flac/ }),
    ).toBeInTheDocument();
  });

  it("maps the files listed afresh when the listing changes after a failed import", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    stubImport(() => apiError(500, "internal", "importing a file failed"));
    const onClose = renderDialog();

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    stubFiles([
      file({ token: "token-0-fresh", placement: { kind: "unplaced", reason: "title_disagrees" } }),
      file({
        index: 1,
        token: "token-1-fresh",
        name: "02 Dogs (Instrumental).flac",
        placement: { kind: "unplaced", reason: "title_disagrees" },
      }),
      file({
        index: 2,
        token: "token-2",
        name: "02 Dogs.flac",
        title: "Dogs",
        track: 2,
        placement: { kind: "fills", track_id: 32, by: "number" },
      }),
    ]);
    await user.click(screen.getByRole("button", { name: IMPORT }));

    const added = await screen.findByRole("radio", { name: /^02 Dogs\.flac/ });
    expect(screen.getByText("importing a file failed")).toBeInTheDocument();
    await vi.waitFor(() => expect(added).toBeChecked());
    expect(screen.getByRole("combobox", { name: "01 Pigs on the Wing 1.flac" })).toHaveTextContent(
      "Don't import",
    );
    expect(screen.getByRole("combobox", { name: "02 Dogs (Instrumental).flac" })).toHaveTextContent(
      "Don't import",
    );
    expect(screen.getByRole("button", { name: "Back" })).toBeInTheDocument();

    const seen = stubImport(imported);
    await user.click(screen.getByRole("button", { name: "Import 1 file" }));

    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(seen.bodies).toEqual([{ files: [{ index: 2, token: "token-2", track_id: 32 }] }]);
  });

  it("starts the mapping over, without asking, when a library event lists different files", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    const queryClient = createAppQueryClient();
    const onClose = renderDialog({ queryClient });

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    stubFiles(FILES.map((listed) => ({ ...listed, token: `${listed.token}-fresh` })));
    await act(() => queryClient.invalidateQueries({ queryKey: ["albums"] }));

    await vi.waitFor(() =>
      expect(
        screen.getByRole("combobox", { name: "02 Dogs (Instrumental).flac" }),
      ).toHaveTextContent("Don't import"),
    );
    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.queryByText("Discard changes?")).not.toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("says a download no longer on its client is gone", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    server.use(
      http.get("/api/albums/5/manual-import/9", () =>
        HttpResponse.json({ error: "not found" }, { status: 404 }),
      ),
    );
    renderDialog();

    await user.click(
      await screen.findByRole("button", { name: /Pink Floyd - Animals \(Instrumentals\)/ }),
    );

    expect(
      await screen.findByText("This download is no longer on its download client."),
    ).toBeInTheDocument();
  });

  it("asks before dropping a changed mapping", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    const onClose = renderDialog();

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    await user.click(screen.getByRole("button", { name: "Cancel" }));

    expect(await screen.findByText("Discard changes?")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("closes without asking once a changed mapping is set back", async () => {
    const user = userEvent.setup();
    stubDownloads([REFUSED]);
    stubFiles(FILES);
    const onClose = renderDialog();

    await user.click(await openRefusedDownload(user));
    await user.click(await screen.findByRole("option", { name: "2. Dogs" }));
    await user.click(screen.getByRole("combobox", { name: "02 Dogs (Instrumental).flac" }));
    await user.click(await screen.findByRole("option", { name: "Don't import" }));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    expect(onClose).toHaveBeenCalled();
    expect(screen.queryByText("Discard changes?")).not.toBeInTheDocument();
  });
});

describe("importSummary", () => {
  it("counts the landed files and the tracks that kept their own", () => {
    expect(
      importSummary([
        { index: 0, track_id: 1, outcome: "imported" },
        { index: 1, track_id: 2, outcome: "already_landed" },
        { index: 2, track_id: 3, outcome: "occupied" },
      ]),
    ).toBe("Imported 2 files. 1 track already had a file, which was kept.");
  });
});
