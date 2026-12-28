import { beforeEach, describe, expect, it } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import type { LibraryLayoutView, LibrarySettingsView, ScanStatusView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { holdClosing } from "@/test/closing";
import { apiError, makeHomeView } from "@/test/fixtures";
import {
  libraryHandlers,
  makeLastScan,
  makeLibraryMockup,
  makeLibraryScanRunning,
} from "@/test/library";
import { makeLibraryLayout } from "@/test/mockups/library-layout";
import { stubDesktop } from "@/test/music";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { server } from "@/test/server";
import { LibraryScanPage, ScanCard } from "@/routes/admin/settings/ScanCard";

const NOW = new Date();
const SWITCH = "Tidy up music folders";
const TURN_ON = "Turn on and scan";
const RUNNING = makeLibraryScanRunning(NOW);

const NOTHING_TO_CHANGE: LibraryLayoutView = {
  ...makeLibraryLayout({ folders: 0, songNames: 0, staying: 3 }),
  left_out: { albums: 4, folders: [{ path: "/music2", reason: "missing" }] },
};

type Layout = "desktop" | "phone";

interface Backend {
  on: boolean;
  scan: ScanStatusView;
  readonly log: string[];
}

// A cider that keeps the switch and starts a scan when asked, and what it was asked. Its other
// switch is on, which no write of this one may change.
function serveTidy({
  on = false,
  layout = makeLibraryLayout(),
  scan = makeLastScan(),
}: { on?: boolean; layout?: LibraryLayoutView; scan?: ScanStatusView } = {}): Backend {
  const backend: Backend = { on, scan, log: [] };
  const settings = (): LibrarySettingsView => ({
    tidy_music_folders: backend.on,
    tag_music_files: true,
    updated_at: null,
  });
  server.use(
    http.get("/api/library-settings", () => HttpResponse.json(settings())),
    http.put("/api/library-settings", async ({ request }) => {
      const body: unknown = await request.json();
      backend.log.push(`PUT ${JSON.stringify(body)}`);
      backend.on = (body as { tidy_music_folders: boolean }).tidy_music_folders;
      return HttpResponse.json(settings());
    }),
    http.get("/api/library/layout", () => {
      backend.log.push("read");
      return HttpResponse.json(layout);
    }),
    http.get("/api/library/scan", () => HttpResponse.json(backend.scan)),
    http.post("/api/library/scan", () => {
      backend.log.push("scan");
      backend.scan = RUNNING;
      return HttpResponse.json(backend.scan);
    }),
    ...libraryHandlers({ ...makeLibraryMockup(NOW), home: makeHomeView() }),
  );
  return backend;
}

function renderScan(layout: Layout, queryClient = testQueryClient()) {
  if (layout === "desktop") {
    stubDesktop();
  }
  const page =
    layout === "desktop" ? (
      <ScanCard />
    ) : (
      <Routes>
        <Route path="/admin/settings/library/scan" element={<LibraryScanPage />} />
      </Routes>
    );
  return renderWithProviders(
    <>
      {page}
      <Toaster />
    </>,
    ["/admin/settings/library/scan"],
    { queryClient },
  );
}

async function theSwitch(on: boolean): Promise<HTMLElement> {
  const toggle = await screen.findByRole("switch", { name: SWITCH });
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(toggle).toHaveAttribute("aria-checked", String(on));
  return toggle;
}

async function openList(user: UserEvent): Promise<HTMLElement> {
  await user.click(await theSwitch(false));
  const dialog = await screen.findByRole("dialog", { name: SWITCH });
  await within(dialog).findByRole("radiogroup", { name: "Show" });
  return dialog;
}

async function closed(): Promise<void> {
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
}

function cardOf(element: HTMLElement): Element | null {
  return element.closest(".shadow-card");
}

function rows(dialog: HTMLElement): string[] {
  return within(within(dialog).getByRole("list", { name: "Albums" }))
    .getAllByRole("listitem")
    .map((row) => row.textContent);
}

describe.each(["desktop", "phone"] as const)("the switch on the %s", (layout) => {
  it("is a row of the last scan's card, off, and says what a scan then does", async () => {
    serveTidy();
    renderScan(layout);

    const toggle = await theSwitch(false);
    const lastScan = await screen.findByText(/^Last scan /);
    expect(cardOf(toggle)).toBe(cardOf(lastScan));
    expect(toggle).toHaveAccessibleDescription(
      "Each scan puts your songs into Artist/Album (Year) folders and names them like new downloads.",
    );
  });

  it("stands in a card of its own under a running scan", async () => {
    serveTidy({ on: true, scan: RUNNING });
    renderScan(layout);

    const toggle = await theSwitch(true);
    const running = screen.getByText(/^Scanning since /);
    expect(cardOf(toggle)).not.toBe(cardOf(running));
    expect(running.compareDocumentPosition(toggle) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("is there before the first scan", async () => {
    serveTidy({ scan: { ...makeLastScan(), state: "idle", started_at: null, finished_at: null } });
    renderScan(layout);

    await theSwitch(false);
    expect(screen.getByRole("button", { name: "Scan my library" })).toBeEnabled();
  });

  it("says so where its setting could not be read, and reads it again on Retry", async () => {
    const user = userEvent.setup();
    serveTidy({ on: true });
    server.use(
      http.get("/api/library-settings", () => apiError(500, "internal", "disk full"), {
        once: true,
      }),
    );
    renderScan(layout);

    const failure = await screen.findByText("Couldn't load the setting for the music folders.");
    expect(failure).toHaveAttribute("role", "alert");
    expect(screen.getByText(SWITCH)).toBeInTheDocument();
    const [retry] = screen.getAllByRole("button", { name: "Retry" });
    if (retry === undefined) {
      throw new Error("each unread switch has its Retry");
    }
    await user.click(retry);

    await theSwitch(true);
  });

  it("counts the albums the last scan tidied up before how long it took", async () => {
    serveTidy({ on: true, scan: { ...makeLastScan(), needs_review: 0, tidied_albums: 1439 } });
    renderScan(layout);

    expect(
      await screen.findByText("2,242 seen · 1,439 tidied up · took 1 min 28 s"),
    ).toBeInTheDocument();
  });

  it("says nothing of the count while a scan runs", async () => {
    serveTidy({ on: true, scan: { ...RUNNING, tidied_albums: 1439 } });
    renderScan(layout);

    await theSwitch(true);
    expect(screen.queryByText(/tidied up/i)).toBeNull();
    expect(screen.queryByText("1,439")).toBeNull();
  });
});

describe("turning it on", () => {
  it("opens the list at once, saying that cider reads the music folders", async () => {
    const user = userEvent.setup();
    let answer = () => {};
    const waiting = new Promise<void>((resolve) => {
      answer = resolve;
    });
    serveTidy();
    server.use(
      http.get("/api/library/layout", async () => {
        await waiting;
        return HttpResponse.json(makeLibraryLayout());
      }),
    );
    renderScan("phone");
    await user.click(await theSwitch(false));

    const dialog = await screen.findByRole("dialog", { name: SWITCH });
    expect(within(dialog).getByText("Reading your music folders…")).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: TURN_ON })).toBeDisabled();
    expect(within(dialog).queryByRole("radiogroup")).toBeNull();

    answer();
    expect(await within(dialog).findByText("16 albums change")).toBeInTheDocument();
    expect(within(dialog).queryByText("Reading your music folders…")).toBeNull();
    expect(within(dialog).getByRole("button", { name: TURN_ON })).toBeEnabled();
  });

  it.each([
    [
      "phone",
      { albums: 1439, songs: 14103 },
      [
        "1,439 albums change",
        "14,103 songs get the folder and name of a new download. No song is copied or deleted.",
      ],
    ],
    [
      "phone",
      { albums: 1, songs: 1 },
      [
        "1 album changes",
        "1 song gets the folder and name of a new download. No song is copied or deleted.",
      ],
    ],
    [
      "desktop",
      { albums: 1439, songs: 14103 },
      [
        "14,103 songs in 1,439 albums get the folder and name of a new download. No song is copied or deleted.",
      ],
    ],
    [
      "desktop",
      { albums: 1, songs: 1 },
      [
        "1 song in 1 album gets the folder and name of a new download. No song is copied or deleted.",
      ],
    ],
    [
      "desktop",
      { albums: 1, songs: 12 },
      [
        "12 songs in 1 album get the folder and name of a new download. No song is copied or deleted.",
      ],
    ],
  ] as const)("says on the %s how much of %o changes", async (layout, counts, lines) => {
    const user = userEvent.setup();
    serveTidy({ layout: { ...makeLibraryLayout(), ...counts } });
    renderScan(layout);

    const dialog = await openList(user);
    for (const line of lines) {
      expect(within(dialog).getByText(line)).toBeInTheDocument();
    }
    expect(within(dialog).getByText("cider can't undo it.")).toBeInTheDocument();
  });

  it("stores the switch, then starts a scan, and shows it running", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    await closed();
    await theSwitch(true);
    expect(backend.log).toEqual([
      "read",
      'PUT {"tidy_music_folders":true,"tag_music_files":true}',
      "scan",
    ]);
  });

  it("just turns on when no album would change, and starts no scan", async () => {
    const user = userEvent.setup();
    const backend = serveTidy({ layout: NOTHING_TO_CHANGE });
    renderScan("desktop");
    await user.click(await theSwitch(false));

    await waitFor(() => expect(backend.on).toBe(true));
    await closed();
    await theSwitch(true);
    expect(backend.log).toEqual(["read", 'PUT {"tidy_music_folders":true,"tag_music_files":true}']);
  });

  it("then says on its row which library folders are left out, while it is on", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: NOTHING_TO_CHANGE });
    renderScan("phone");
    await user.click(await theSwitch(false));

    const notice = "On, but /music2 is left out, cider can't find it.";
    expect(await screen.findByText(notice)).toBeInTheDocument();
    await user.click(await theSwitch(true));
    await theSwitch(false);
    expect(screen.queryByText(notice)).toBeNull();
  });

  it("says nothing more when every folder is in place", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: makeLibraryLayout({ folders: 0, songNames: 0, staying: 0 }) });
    renderScan("phone");
    await user.click(await theSwitch(false));

    await theSwitch(true);
    expect(screen.queryByText(/^On, but/)).toBeNull();
  });

  it("keeps the words of the reading as it closes with nothing to change", async () => {
    holdClosing();
    const user = userEvent.setup();
    const backend = serveTidy({ layout: NOTHING_TO_CHANGE });
    renderScan("phone");
    await user.click(await theSwitch(false));

    await waitFor(() => expect(backend.on).toBe(true));
    expect(screen.getByText("Reading your music folders…")).toBeInTheDocument();
    expect(screen.queryByText("0 albums change")).toBeNull();
  });

  it("stays off when it is closed, also while cider still reads", async () => {
    const user = userEvent.setup();
    let answer = () => {};
    const waiting = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const backend = serveTidy();
    let answered = false;
    server.use(
      http.get("/api/library/layout", async () => {
        await waiting;
        answered = true;
        return HttpResponse.json(NOTHING_TO_CHANGE);
      }),
    );
    renderScan("phone");
    await user.click(await theSwitch(false));
    await user.click(await screen.findByRole("button", { name: "Cancel" }));
    await closed();
    answer();
    await waitFor(() => expect(answered).toBe(true));

    // The next opening's own answer is in, so the one before it had its time to act.
    server.use(http.get("/api/library/layout", () => HttpResponse.json(makeLibraryLayout())));
    await user.click(await theSwitch(false));
    expect(await screen.findByText("16 albums change")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await closed();
    await theSwitch(false);
    expect(backend.log).toEqual([]);
  });

  it("says so when the folders could not be read, and reads them again on Retry", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    server.use(
      http.get(
        "/api/library/layout",
        () => apiError(503, "timeout", "the request took longer than 30 s"),
        { once: true },
      ),
    );
    renderScan("desktop");
    await user.click(await theSwitch(false));

    const dialog = await screen.findByRole("dialog", { name: SWITCH });
    const failure = await within(dialog).findByRole("alert");
    expect(failure).toHaveTextContent("Couldn't read your music folders");
    expect(failure).toHaveTextContent("the request took longer than 30 s");
    expect(within(dialog).getByText("The switch stays off.")).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: TURN_ON })).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Retry" }));

    expect(await within(dialog).findByRole("button", { name: TURN_ON })).toBeEnabled();
    expect(within(dialog).queryByRole("alert")).toBeNull();
    expect(backend.on).toBe(false);
  });

  it("reads the folders again at each opening", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await closed();
    await openList(user);

    expect(backend.log).toEqual(["read", "read"]);
  });

  it("takes a scan that already runs for the one it wanted", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    server.use(
      http.post("/api/library/scan", () => {
        backend.scan = RUNNING;
        return apiError(409, "conflict", "a scan is already running");
      }),
    );
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    await theSwitch(true);
    expect(screen.queryByText(/did not start/)).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("stays on when its scan does not start, and says so until one does", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    server.use(
      http.post("/api/library/scan", () => apiError(500, "internal", "the disk is full"), {
        once: true,
      }),
    );
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await screen.findByText("On, but the scan did not start.")).toBeInTheDocument();
    expect(await screen.findByRole("alert")).toHaveTextContent("the disk is full");
    await closed();
    await theSwitch(true);
    expect(backend.on).toBe(true);

    await user.click(screen.getByRole("button", { name: "Scan again" }));
    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    expect(screen.queryByText("On, but the scan did not start.")).toBeNull();
  });

  it("no longer says that its scan did not start once one runs, whoever started it", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    server.use(
      http.post("/api/library/scan", () => apiError(500, "internal", "database is locked")),
    );
    const queryClient = testQueryClient();
    const reread = () =>
      act(() => queryClient.invalidateQueries({ queryKey: queryKeys.scanStatus() }));
    renderScan("desktop", queryClient);

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));
    await screen.findByText("On, but the scan did not start.");

    backend.scan = RUNNING;
    await reread();
    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    expect(screen.queryByText("On, but the scan did not start.")).toBeNull();

    backend.scan = { ...makeLastScan(), started_at: RUNNING.started_at ?? null };
    await reread();
    expect(await screen.findByText(/^Last scan /)).toBeInTheDocument();
    expect(screen.queryByText("On, but the scan did not start.")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the list open with the reason when the switch could not be stored", async () => {
    const user = userEvent.setup();
    const backend = serveTidy();
    server.use(
      http.put("/api/library-settings", () => apiError(500, "internal", "the disk is full"), {
        once: true,
      }),
    );
    renderScan("phone");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("the disk is full");
    expect(backend.log).toEqual(["read"]);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    await closed();
    expect(backend.log).toEqual([
      "read",
      'PUT {"tidy_music_folders":true,"tag_music_files":true}',
      "scan",
    ]);
  });

  it("can be asked for once, while it is stored and as the list closes", async () => {
    holdClosing();
    const user = userEvent.setup();
    const backend = serveTidy();
    renderScan("desktop");

    const dialog = await openList(user);
    const button = within(dialog).getByRole("button", { name: TURN_ON });
    await user.dblClick(button);
    expect(button).toHaveTextContent("Turning on…");
    expect(button).toBeDisabled();

    await waitFor(() => expect(backend.log).toContain("scan"));
    await waitFor(() => expect(dialog).toHaveAttribute("data-state", "closed"));
    expect(button).toBeDisabled();
    await user.click(button);
    expect(backend.log).toEqual([
      "read",
      'PUT {"tidy_music_folders":true,"tag_music_files":true}',
      "scan",
    ]);
  });

  it("has the pages that show folders and files read again", async () => {
    const user = userEvent.setup();
    serveTidy();
    const queryClient = testQueryClient();
    queryClient.setQueryData(queryKeys.albumFiles(3), []);
    queryClient.setQueryData(queryKeys.movies(), []);
    renderScan("desktop", queryClient);

    const dialog = await openList(user);
    const stale = (key: readonly unknown[]) => queryClient.getQueryState(key)?.isInvalidated;
    expect(stale(queryKeys.albumFiles(3))).toBe(false);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    await waitFor(() => expect(stale(queryKeys.albumFiles(3))).toBe(true));
    expect(stale(queryKeys.movies())).toBe(false);
  });
});

describe("turning it off", () => {
  it("asks nothing, and Undo puts it back without the list", async () => {
    const user = userEvent.setup();
    const backend = serveTidy({ on: true });
    renderScan("desktop");
    await user.click(await theSwitch(true));

    expect(await screen.findByText(`${SWITCH}: off`)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    await theSwitch(false);
    await user.click(screen.getByRole("button", { name: "Undo" }));

    await waitFor(() => expect(backend.on).toBe(true));
    await theSwitch(true);
    expect(backend.log).toEqual([
      'PUT {"tidy_music_folders":false,"tag_music_files":true}',
      'PUT {"tidy_music_folders":true,"tag_music_files":true}',
    ]);
  });
});

describe("the three lists", () => {
  const LAYOUT: LibraryLayoutView = {
    ...makeLibraryLayout(),
    folders: [
      {
        album_id: 1,
        old_folders: ["Bright Cellar/Paper Moons CD1", "Bright Cellar/Paper Moons CD2"],
        folder: "Bright Cellar/Paper Moons (2009)",
        songs: 23,
      },
      { album_id: 2, old_folders: ["A/A - B"], folder: "A/B (2021)", songs: 1 },
    ],
    song_names: [
      {
        album_id: 3,
        folder: "Bright Cellar/Two Rooms (2014)",
        old_name: "CD1/01.flac",
        new_name: "01-01 - Front Room.flac",
        songs: 24,
      },
    ],
    staying: [
      { album_id: 4, folder: "C/D", reason: { kind: "unknown_songs", first: "02.mp3", more: 1 } },
    ],
  };

  it("name every old folder and the new one, one song's old and new name, and why an album stays", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: LAYOUT });
    renderScan("phone");

    const dialog = await openList(user);
    expect(
      within(dialog)
        .getAllByRole("radio")
        .map((chip) => chip.textContent),
    ).toEqual(["Folders 2", "Song names 1", "Staying 1"]);
    expect(rows(dialog)).toEqual([
      "Bright Cellar/Paper Moons CD1 Bright Cellar/Paper Moons CD2 →becomes Bright Cellar/Paper Moons (2009) 23 songs",
      "A/A - B →becomes A/B (2021) 1 song",
    ]);

    await user.click(within(dialog).getByRole("radio", { name: "Song names 1" }));
    expect(rows(dialog)).toEqual([
      "Bright Cellar/Two Rooms (2014) CD1/01.flac →becomes 01-01 - Front Room.flac 24 songs",
    ]);

    await user.click(within(dialog).getByRole("radio", { name: "Staying 1" }));
    expect(rows(dialog)).toEqual(["C/D cider does not know 02.mp3 and 1 more song"]);
  });

  it("show 50 rows, then 50 more, each list on its own", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: makeLibraryLayout({ folders: 120, songNames: 60 }) });
    renderScan("desktop");

    const dialog = await openList(user);
    expect(rows(dialog)).toHaveLength(50);
    await user.click(within(dialog).getByRole("button", { name: "Show 50 more · 70 left" }));
    expect(rows(dialog)).toHaveLength(100);

    await user.click(within(dialog).getByRole("radio", { name: "Song names 60" }));
    expect(rows(dialog)).toHaveLength(50);
    await user.click(within(dialog).getByRole("button", { name: "Show 10 more" }));
    expect(rows(dialog)).toHaveLength(60);
    expect(within(dialog).queryByRole("button", { name: /^Show / })).toBeNull();

    await user.click(within(dialog).getByRole("radio", { name: "Folders 120" }));
    expect(rows(dialog)).toHaveLength(100);
    expect(within(dialog).getByRole("button", { name: "Show 20 more" })).toBeInTheDocument();
  });

  it("open on the song names when no folder changes, and say of an empty one that it is", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: makeLibraryLayout({ folders: 0, songNames: 2, staying: 0 }) });
    renderScan("desktop");

    const dialog = await openList(user);
    expect(within(dialog).getByRole("radio", { name: "Song names 2" })).toBeChecked();
    await user.click(within(dialog).getByRole("radio", { name: "Folders 0" }));
    expect(within(dialog).getByText("No album gets another folder.")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("radio", { name: "Staying 0" }));
    expect(within(dialog).getByText("No album has to stay as it is.")).toBeInTheDocument();
    expect(within(dialog).queryByRole("list")).toBeNull();
  });

  it("say so when only the folders change", async () => {
    const user = userEvent.setup();
    serveTidy({ layout: makeLibraryLayout({ folders: 2, songNames: 0 }) });
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("radio", { name: "Song names 0" }));
    expect(within(dialog).getByText("No album gets new song names alone.")).toBeInTheDocument();
  });

  it("stand under a line for each library folder that is left out", async () => {
    const user = userEvent.setup();
    serveTidy({
      layout: {
        ...makeLibraryLayout(),
        left_out: {
          albums: 7,
          folders: [
            { path: "/music2", reason: "missing" },
            { path: "/mnt/usb/music", reason: "case_blind" },
          ],
        },
      },
    });
    renderScan("desktop");

    const dialog = await openList(user);
    const lines = within(dialog)
      .getAllByText(/is left out/)
      .map((line) => line.textContent);
    expect(lines).toEqual([
      "/music2 is left out, cider can't find it",
      "/mnt/usb/music is left out, its disk does not tell upper from lower case",
    ]);
  });

  it("have no such line when every library folder is used", async () => {
    const user = userEvent.setup();
    serveTidy();
    renderScan("desktop");

    const dialog = await openList(user);
    expect(within(dialog).queryByText(/is left out/)).toBeNull();
  });
});

describe("the dialog", () => {
  beforeEach(() => {
    serveTidy();
  });

  it("closes from its corner on a computer", async () => {
    const user = userEvent.setup();
    renderScan("desktop");

    const dialog = await openList(user);
    await user.click(within(dialog).getByRole("button", { name: "Close" }));
    await closed();
    await theSwitch(false);
  });

  it("closes on Escape", async () => {
    const user = userEvent.setup();
    renderScan("phone");

    await openList(user);
    await user.keyboard("{Escape}");
    await closed();
    await theSwitch(false);
  });
});
