import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import type { LibrarySettingsView, ScanStatusView } from "@/lib/api";
import { holdClosing } from "@/test/closing";
import { apiError, makeHomeView } from "@/test/fixtures";
import {
  libraryHandlers,
  makeLastScan,
  makeLibraryMockup,
  makeLibraryScanRunning,
} from "@/test/library";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { LibraryScanPage, ScanCard } from "@/routes/admin/settings/ScanCard";

const NOW = new Date();
const SWITCH = "Write names into songs";
const TIDY = "Tidy up music folders";
const QUESTION = "Write names into your songs?";
const TURN_ON = "Turn on and scan";
const NOT_STARTED = "On, but the scan did not start.";
const RUNNING = makeLibraryScanRunning(NOW);

type Layout = "desktop" | "phone";

interface Backend {
  names: boolean;
  tidy: boolean;
  scan: ScanStatusView;
  readonly log: string[];
}

// A cider that keeps both switches in one row, as the real one does, and starts a scan when asked;
// `log` is what it was asked, a write as `names on, tidy off`.
function serve({
  names = false,
  tidy = false,
  scan = makeLastScan(),
}: { names?: boolean; tidy?: boolean; scan?: ScanStatusView } = {}): Backend {
  const backend: Backend = { names, tidy, scan, log: [] };
  const settings = (): LibrarySettingsView => ({
    tidy_music_folders: backend.tidy,
    tag_music_files: backend.names,
    updated_at: null,
  });
  const word = (on: boolean) => (on ? "on" : "off");
  server.use(
    http.get("/api/library-settings", () => HttpResponse.json(settings())),
    http.put<never, LibrarySettingsView>("/api/library-settings", async ({ request }) => {
      const body = await request.json();
      backend.names = body.tag_music_files;
      backend.tidy = body.tidy_music_folders;
      backend.log.push(`names ${word(backend.names)}, tidy ${word(backend.tidy)}`);
      return HttpResponse.json(settings());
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

function renderScan(layout: Layout) {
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
  );
}

async function theSwitch(on: boolean, name = SWITCH): Promise<HTMLElement> {
  const toggle = await screen.findByRole("switch", { name });
  await waitFor(() => expect(toggle).toBeEnabled());
  await waitFor(() => expect(toggle).toHaveAttribute("aria-checked", String(on)));
  return toggle;
}

async function openQuestion(user: UserEvent): Promise<HTMLElement> {
  await user.click(await theSwitch(false));
  return screen.findByRole("dialog", { name: QUESTION });
}

async function closed(): Promise<void> {
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
}

function cardOf(element: HTMLElement): Element | null {
  return element.closest(".shadow-card");
}

function held(): { until: Promise<void>; release: () => void } {
  let release = () => {};
  const until = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { until, release };
}

describe.each(["desktop", "phone"] as const)("the switch on the %s", (layout) => {
  it("stands right under the one for the music folders, off, and says what a scan then does", async () => {
    serve();
    renderScan(layout);

    const toggle = await theSwitch(false);
    const card = cardOf(toggle);
    expect(card).toBe(cardOf(await screen.findByText(/^Last scan /)));
    expect(card?.lastElementChild).toContainElement(toggle);
    expect(card?.lastElementChild?.previousElementSibling).toContainElement(
      await theSwitch(false, TIDY),
    );
    expect(toggle).toHaveAccessibleDescription(
      "Scans and new downloads write the album, artist, numbers, year and MusicBrainz ids into your songs. The sound stays the same.",
    );
  });

  it("stands with the other one in a card of their own under a running scan", async () => {
    serve({ names: true, scan: RUNNING });
    renderScan(layout);

    const toggle = await theSwitch(true);
    const running = screen.getByText(/^Scanning since /);
    expect(cardOf(toggle)).toBe(cardOf(await theSwitch(false, TIDY)));
    expect(cardOf(toggle)).not.toBe(cardOf(running));
    expect(running.compareDocumentPosition(toggle) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("says so where its setting could not be read, and reads it again on Retry", async () => {
    const user = userEvent.setup();
    serve({ names: true });
    server.use(
      http.get("/api/library-settings", () => apiError(500, "internal", "disk full"), {
        once: true,
      }),
    );
    renderScan(layout);

    const failure = await screen.findByText("Couldn't load the setting for the names in songs.");
    expect(failure).toHaveAttribute("role", "alert");
    expect(screen.getByText(SWITCH)).toBeInTheDocument();
    const [first] = screen.getAllByRole("button", { name: "Retry" });
    if (first === undefined) {
      throw new Error("each unread switch has its Retry");
    }
    await user.click(first);

    await theSwitch(true);
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it.each([
    [15_455, 1439, "2,242 seen · 1,439 tidied up · 15,455 songs named · took 1 min 28 s"],
    [1, 0, "2,242 seen · 1 song named · took 1 min 28 s"],
    [0, 0, "2,242 seen · took 1 min 28 s"],
  ])("counts %d songs named by the last scan", async (named_songs, tidied_albums, line) => {
    serve({ scan: { ...makeLastScan(), needs_review: 0, tidied_albums, named_songs } });
    renderScan(layout);

    expect(await screen.findByText(line)).toBeInTheDocument();
  });

  it("says nothing of the count while a scan runs", async () => {
    serve({ names: true, scan: { ...RUNNING, named_songs: 15_455 } });
    renderScan(layout);

    await theSwitch(true);
    expect(screen.queryByText(/named/)).toBeNull();
    expect(screen.queryByText("15,455")).toBeNull();
  });

  it("asks before it goes on, then stores it, starts a scan and shows it running", async () => {
    const user = userEvent.setup();
    const backend = serve();
    renderScan(layout);

    const dialog = await openQuestion(user);
    expect(dialog).toHaveAccessibleDescription(
      "What a song says about itself today is replaced by what cider knows, and cider can't undo it. The first scan reads every song and can take an hour or more. Songs that share their file with a download become files of their own and take that space again.",
    );
    expect(backend.log).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    await closed();
    await theSwitch(true);
    expect(backend.log).toEqual(["names on, tidy off", "scan"]);
  });
});

describe("turning it on", () => {
  it("changes nothing when the question is cancelled", async () => {
    const user = userEvent.setup();
    const backend = serve();
    renderScan("phone");

    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await closed();
    await theSwitch(false);
    expect(backend.log).toEqual([]);
  });

  it("takes a scan that already runs for the one it wanted", async () => {
    const user = userEvent.setup();
    const backend = serve();
    server.use(
      http.post("/api/library/scan", () => {
        backend.scan = RUNNING;
        return apiError(409, "conflict", "a scan is already running");
      }),
    );
    renderScan("desktop");

    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    await theSwitch(true);
    expect(screen.queryByText(NOT_STARTED)).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("stays on when its scan does not start, and says so on its own row until one does", async () => {
    const user = userEvent.setup();
    const backend = serve();
    server.use(
      http.post("/api/library/scan", () => apiError(500, "internal", "the disk is full"), {
        once: true,
      }),
    );
    renderScan("desktop");

    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    const words = await screen.findByText(NOT_STARTED);
    expect(words.closest("label")).toContainElement(await theSwitch(true));
    expect(await screen.findByRole("alert")).toHaveTextContent("the disk is full");
    await closed();
    expect(backend.names).toBe(true);

    await user.click(screen.getByRole("button", { name: "Scan again" }));
    expect(await screen.findByText(/^Scanning since /)).toBeInTheDocument();
    expect(screen.queryByText(NOT_STARTED)).toBeNull();
  });

  it("takes a scan that ran as it went on for its own once that one ended", async () => {
    const user = userEvent.setup();
    const backend = serve({ scan: RUNNING });
    server.use(
      http.post("/api/library/scan", () => apiError(409, "conflict", "a scan is already running")),
    );
    renderScan("desktop");
    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));
    await closed();
    await theSwitch(true);

    backend.scan = { ...makeLastScan(), started_at: RUNNING.started_at ?? null };
    await screen.findByText(/^Last scan /, undefined, { timeout: 5000 });
    server.use(http.post("/api/library/scan", () => apiError(500, "internal", "the disk is full")));
    await user.click(screen.getByRole("button", { name: "Scan again" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("the disk is full");
    expect(screen.queryByText(NOT_STARTED)).toBeNull();
  });

  it("keeps the question open with the reason when the switch could not be stored", async () => {
    const user = userEvent.setup();
    const backend = serve();
    server.use(
      http.put("/api/library-settings", () => apiError(500, "internal", "the disk is full"), {
        once: true,
      }),
    );
    renderScan("phone");

    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("the disk is full");
    expect(backend.log).toEqual([]);
    const [close] = within(dialog).getAllByRole("button", { name: "Close" });
    if (close === undefined) {
      throw new Error("a refused question has its Close");
    }
    await user.click(close);
    await closed();

    const again = await openQuestion(user);
    expect(within(again).queryByRole("alert")).toBeNull();
    await user.click(within(again).getByRole("button", { name: TURN_ON }));
    await closed();
    await theSwitch(true);
    expect(backend.log).toEqual(["names on, tidy off", "scan"]);
  });

  it("can be asked for once, while it is stored and as the question closes", async () => {
    holdClosing();
    const user = userEvent.setup();
    const backend = serve();
    renderScan("desktop");

    const dialog = await openQuestion(user);
    const button = within(dialog).getByRole("button", { name: TURN_ON });
    await user.dblClick(button);
    await waitFor(() => expect(backend.log).toContain("scan"));
    await waitFor(() => expect(dialog).toHaveAttribute("data-state", "closed"));
    button.click();

    await theSwitchBehind(true);
    expect(backend.log).toEqual(["names on, tidy off", "scan"]);
  });
});

async function theSwitchBehind(on: boolean): Promise<void> {
  const toggle = await screen.findByRole("switch", { name: SWITCH, hidden: true });
  await waitFor(() => expect(toggle).toHaveAttribute("aria-checked", String(on)));
}

describe("turning it off", () => {
  it("asks nothing, and Undo puts it back without the question or a scan", async () => {
    const user = userEvent.setup();
    const backend = serve({ names: true, tidy: true });
    renderScan("desktop");
    await user.click(await theSwitch(true));

    expect(await screen.findByText(`${SWITCH}: off`)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    await theSwitch(false);
    await user.click(screen.getByRole("button", { name: "Undo" }));

    await waitFor(() => expect(backend.names).toBe(true));
    await theSwitch(true);
    expect(backend.log).toEqual(["names off, tidy on", "names on, tidy on"]);
  });
});

describe("both switches", () => {
  async function turnTidyOn(user: UserEvent): Promise<void> {
    await user.click(await theSwitch(false, TIDY));
    const dialog = await screen.findByRole("dialog", { name: TIDY });
    const accept = within(dialog).getByRole("button", { name: TURN_ON });
    await waitFor(() => expect(accept).toBeEnabled());
    await user.click(accept);
    await closed();
  }

  it("both go on in quick succession, neither putting the other back", async () => {
    const user = userEvent.setup();
    const backend = serve();
    renderScan("desktop");

    await turnTidyOn(user);
    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    await closed();
    await theSwitch(true);
    await theSwitch(true, TIDY);
    expect(backend.log.filter((entry) => entry !== "scan")).toEqual([
      "names off, tidy on",
      "names on, tidy on",
    ]);
  });

  it("the second waits while the first's write is on its way, and keeps what it wrote", async () => {
    const user = userEvent.setup();
    const backend = serve({ tidy: true });
    const { until, release } = held();
    let writing = false;
    server.use(
      http.put<never, LibrarySettingsView>(
        "/api/library-settings",
        async ({ request }) => {
          const body = await request.json();
          writing = true;
          await until;
          backend.names = body.tag_music_files;
          backend.tidy = body.tidy_music_folders;
          backend.log.push("the first write");
          return HttpResponse.json({ ...body, updated_at: null });
        },
        { once: true },
      ),
    );
    renderScan("desktop");

    await user.click(await theSwitch(true, TIDY));
    await waitFor(() => expect(writing).toBe(true));
    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));
    expect(backend.log).toEqual([]);
    release();

    await closed();
    await theSwitch(true);
    await theSwitch(false, TIDY);
    expect(backend.log).toEqual(["the first write", "names on, tidy off", "scan"]);
  });

  it("shows it on though the read after the other's write comes in late", async () => {
    const user = userEvent.setup();
    const backend = serve({ tidy: true });
    renderScan("desktop");
    await theSwitch(true, TIDY);
    const { until, release } = held();
    let answered = false;
    let reads = 0;
    server.use(
      http.get("/api/library-settings", async () => {
        reads += 1;
        const row = {
          tidy_music_folders: backend.tidy,
          tag_music_files: backend.names,
          updated_at: null,
        };
        // The first read is the write's own, the second the one after it.
        if (reads === 2) {
          await until;
          answered = true;
        }
        return HttpResponse.json(row);
      }),
    );

    await user.click(await theSwitch(true, TIDY));
    await waitFor(() => expect(reads).toBe(2));
    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));
    await screen.findByText(/^Scanning since /);
    release();
    await waitFor(() => expect(answered).toBe(true));

    await closed();
    await theSwitch(true);
    await theSwitch(false, TIDY);
  });

  it("only the one whose scan did not start says so", async () => {
    const user = userEvent.setup();
    const backend = serve();
    renderScan("desktop");
    await turnTidyOn(user);
    await screen.findByText(/^Scanning since /);

    backend.scan = { ...makeLastScan(), started_at: RUNNING.started_at ?? null };
    await screen.findByText(/^Last scan /, undefined, { timeout: 5000 });
    server.use(http.post("/api/library/scan", () => apiError(500, "internal", "the disk is full")));
    const dialog = await openQuestion(user);
    await user.click(within(dialog).getByRole("button", { name: TURN_ON }));

    const words = await screen.findAllByText(NOT_STARTED);
    expect(words.map((line) => line.closest("label")?.textContent)).toEqual([
      expect.stringContaining(SWITCH),
    ]);
  });
});
