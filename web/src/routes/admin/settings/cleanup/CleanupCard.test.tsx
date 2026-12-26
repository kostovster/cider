import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Link, Route, Routes } from "react-router";
import { Toaster } from "sonner";
import { z } from "zod";

import type {
  CleanupReport,
  CleanupRunView,
  CleanupSettingsView,
  ManualCleanupRun,
} from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { makeCleanupPolicy, makeCleanupRuns } from "@/test/library";
import { stubDesktop } from "@/test/music";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { server } from "@/test/server";
import {
  CleanupCard,
  CleanupPage,
  CleanupSummaryRow,
} from "@/routes/admin/settings/cleanup/CleanupCard";
import { apiError } from "@/test/fixtures";

const NOW = new Date(2026, 10, 13, 18, 0);

const SETTINGS: CleanupSettingsView = {
  enabled: true,
  report_only: true,
  cadence: "daily",
  schedule_time: "05:00",
  weekday: null,
  margin_hours: 48,
  watch_accounts: [
    { id: 1, name: "owner" },
    { id: 2, name: "kim" },
  ],
  watch_quorum: 2,
  watch_quorum_rule: "half",
  updated_at: 1700000000,
};

const DELETE_MODE: CleanupSettingsView = { ...SETTINGS, report_only: false };

// Five saved accounts under at least half: three of them must have watched.
const FIVE_AT_HALF: CleanupSettingsView = {
  ...SETTINGS,
  watch_accounts: [
    { id: 1, name: "owner" },
    { id: 2, name: "kim" },
    { id: 3, name: "alex" },
    { id: 4, name: "Robin" },
    { id: 5, name: "jo" },
  ],
  watch_quorum: 3,
};

const FIVE_ANY_TWO: CleanupSettingsView = {
  ...FIVE_AT_HALF,
  watch_quorum: 2,
  watch_quorum_rule: "any_two",
};

const putBody = z.record(z.string(), z.unknown());

// The whole-row PUT that SETTINGS saves back unchanged.
const BODY = {
  enabled: true,
  report_only: true,
  cadence: "daily",
  schedule_time: "05:00",
  weekday: null,
  margin_hours: 48,
  watch_accounts: SETTINGS.watch_accounts,
  watch_quorum_rule: "half",
};

function report(movies: number, episodes: number): CleanupReport {
  return {
    movies: Array.from({ length: movies }, (_, i) => ({
      movie_id: i + 1,
      title: `Movie ${i + 1}`,
      bytes: 1_000_000_000,
    })),
    episodes: Array.from({ length: episodes }, (_, i) => ({
      series_id: 1,
      series_title: "Show",
      season: 1,
      episode: i + 1,
      bytes: 1_000_000_000,
      file_deleted: true,
    })),
    accounts: [],
    skipped: 0,
    reason: null,
  };
}

function run(id: number, mode: string, body: CleanupReport): CleanupRunView {
  return { id, mode, ran_at: Math.floor(NOW.getTime() / 1000) - 3600 * id, report: body };
}

function stubReads(settings: CleanupSettingsView = SETTINGS, runs: CleanupRunView[] = []) {
  server.use(
    http.get("/api/cleanup", () => HttpResponse.json(settings)),
    http.get("/api/cleanup/runs", () => HttpResponse.json(runs)),
    http.get("/api/cleanup/run", () => HttpResponse.json({ state: "idle" })),
    http.get("/api/cleanup/accounts", () =>
      HttpResponse.json([
        { id: 1, name: "owner" },
        { id: 2, name: "kim" },
        { id: 3, name: "alex" },
      ]),
    ),
    http.get("/api/plex-settings", () =>
      HttpResponse.json({ url: "http://127.0.0.1:32400", has_token: true }),
    ),
  );
}

// The 409 every cleanup action answers while Plex is not connected.
const PLEX_NOT_CONNECTED =
  "Watched-media cleanup needs a Plex server. Connect one under Settings → Media servers.";

function plexNotConnected() {
  return apiError(409, "conflict", PLEX_NOT_CONNECTED);
}

const NOW_SECS = Math.floor(NOW.getTime() / 1000);
const RUN_POLL_MS = 3_000;
const REPORT_RUNNING =
  "A report is running, started today at 18:00. It shows under Last run once it is done.";
const ALREADY_RUNNING = "A cleanup is already running. Try again once it has ended.";
const STOPPED_RUN: CleanupRunView = {
  ...run(1, "report", { ...report(0, 0), reason: "Plex took too long to answer." }),
  ran_at: NOW_SECS,
};
const UNSAVED: ManualCleanupRun = {
  state: "unsaved",
  mode: "report",
  ended_at: NOW_SECS,
  message: "cider could not save the report. Its log says why.",
};
const UNSAVED_LINE = /^Today at 18:00 · cider could not save the report\. Its log says why\.$/;

// Serves the run's state from `run`, which a start sets to running, and records what was asked.
function serveManualRun(run: ManualCleanupRun) {
  const served = { run, reads: 0, modes: [] as (string | null)[] };
  server.use(
    http.get("/api/cleanup/run", () => {
      served.reads += 1;
      return HttpResponse.json(served.run);
    }),
    http.post("/api/cleanup/run", ({ request }) => {
      served.modes.push(new URL(request.url).searchParams.get("mode"));
      served.run = { state: "running", mode: "report", since: NOW_SECS };
      return HttpResponse.json(served.run, { status: 202 });
    }),
  );
  return served;
}

function capturePut(stored: CleanupSettingsView = SETTINGS) {
  const bodies: Record<string, unknown>[] = [];
  server.use(
    http.put("/api/cleanup", async ({ request }) => {
      bodies.push((await request.json()) as Record<string, unknown>);
      return HttpResponse.json(stored);
    }),
  );
  return bodies;
}

// The card with its form open, as a link to #cleanup opens it.
const OPEN = "/admin/settings/library#cleanup";

async function marginInput() {
  const margin = await screen.findByLabelText("Hours to wait after the last watch");
  // Type only after the baseline lands, or the reset clobbers the typed value.
  await waitFor(() => expect(margin).toHaveValue("48"));
  return margin;
}

describe("CleanupCard from lg", () => {
  beforeEach(() => {
    stubDesktop();
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("sums the policy up in four lines, the form behind Edit", async () => {
    stubReads(SETTINGS, [run(1, "report", report(0, 0))]);
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />);

    const group = await screen.findByRole("region", { name: "Watched-media cleanup" });
    await waitFor(() =>
      expect(within(group).getByText("Mode").parentElement).toHaveTextContent("ModeReport only"),
    );
    expect(within(group).getByText("Runs").parentElement).toHaveTextContent(
      "RunsDaily at 05:00 · 48 h after the last watch",
    );
    expect(within(group).getByText("Counts").parentElement).toHaveTextContent(
      "Counts2 of kim and owner must have watched",
    );
    expect(
      await within(group).findByText("Today 17:00 · found nothing to delete"),
    ).toBeInTheDocument();
    expect(within(group).queryByLabelText("Hours to wait after the last watch")).toBeNull();

    await user.click(within(group).getByRole("button", { name: "Edit cleanup" }));

    expect(await within(group).findByText("Music is never deleted.")).toBeInTheDocument();
    expect(within(group).getByLabelText("Hours to wait after the last watch")).toBeInTheDocument();
  });

  it("draws the form in place of the lines it edits, over Last run", async () => {
    stubReads(SETTINGS, [run(1, "report", report(2, 0))]);
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />);
    const group = await screen.findByRole("region", { name: "Watched-media cleanup" });
    await user.click(await within(group).findByRole("button", { name: "View report" }));

    await user.click(within(group).getByRole("button", { name: "Edit cleanup" }));

    const margin = await within(group).findByLabelText("Hours to wait after the last watch");
    expect(
      within(group)
        .getAllByText(/^(Mode|Runs|Counts|Last run)$/)
        .map((el) => el.textContent),
    ).toEqual(["Mode", "Runs", "Last run"]);
    const lastRun = within(group).getByText("Last run");
    expect(margin.compareDocumentPosition(lastRun)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    // The report opened before Edit stays open.
    expect(within(group).getByRole("button", { name: "Hide report" })).toBeInTheDocument();

    await user.click(within(group).getByRole("button", { name: "Close cleanup" }));

    expect(within(group).getByText("Counts")).toBeInTheDocument();
  });

  it("closes the form once a save lands", async () => {
    stubReads();
    capturePut();
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />, [OPEN]);

    const margin = await marginInput();
    await user.type(margin, "1");
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(screen.queryByLabelText("Hours to wait after the last watch")).toBeNull(),
    );
    expect(screen.getByRole("button", { name: "Edit cleanup" })).toBeInTheDocument();
  });

  it("loads the policy and lists the discovered accounts", async () => {
    stubReads();
    renderWithProviders(<CleanupCard />, [OPEN]);

    expect(await screen.findByLabelText("owner")).toBeChecked();
    expect(screen.getByLabelText("kim")).toBeChecked();
    // alex exists in Plex but is not part of the saved rule.
    expect(screen.getByLabelText("alex")).not.toBeChecked();
  });

  it("saves the edited policy as a whole row with the ticked accounts", async () => {
    stubReads();
    const bodies = capturePut({ ...SETTINGS, watch_accounts: [] });
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />, [OPEN]);

    await user.click(await screen.findByLabelText("alex"));
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toMatchObject({
      enabled: true,
      report_only: true,
      cadence: "daily",
      schedule_time: "05:00",
      weekday: null,
      margin_hours: 48,
    });
    const accounts = (bodies[0] as unknown as { watch_accounts: { id: number }[] }).watch_accounts;
    expect(accounts.map((a) => a.id).sort()).toEqual([1, 2, 3]);
  });

  it("states when runs fire and how long they wait, with no cadence control", async () => {
    stubReads();
    renderWithProviders(<CleanupCard />, [OPEN]);

    await marginInput();
    expect(screen.getByText("Daily at")).toBeInTheDocument();
    expect(screen.getByText("server time")).toBeInTheDocument();
    expect(screen.getByText("hours after the last watch")).toBeInTheDocument();
    expect(screen.queryByLabelText("Cadence")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Weekday")).not.toBeInTheDocument();
  });

  it("names the weekday of a weekly schedule and echoes it back unchanged", async () => {
    const weekly: CleanupSettingsView = { ...SETTINGS, cadence: "weekly", weekday: 6 };
    stubReads(weekly);
    const bodies = capturePut(weekly);
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />, [OPEN]);

    const margin = await marginInput();
    expect(screen.getByText("Every Sunday at")).toBeInTheDocument();
    await user.clear(margin);
    await user.type(margin, "72");
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ ...BODY, cadence: "weekly", weekday: 6, margin_hours: 72 });
  });

  it("blocks a zero wait before any PUT fires", async () => {
    stubReads();
    const bodies = capturePut();
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />, [OPEN]);

    const margin = await marginInput();
    await user.clear(margin);
    await user.type(margin, "0");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByText("At least 1 hour")).toBeInTheDocument();
    expect(bodies).toHaveLength(0);
  });

  it("offers the saved and last-run accounts when Plex is not connected", async () => {
    const lastRun = { ...report(0, 0), accounts: [{ id: 4, name: "guest" }] };
    stubReads(SETTINGS, [run(1, "report", lastRun)]);
    server.use(http.get("/api/cleanup/accounts", plexNotConnected));
    renderWithProviders(<CleanupCard />, [OPEN]);

    expect(await screen.findByLabelText("owner")).toBeChecked();
    expect(screen.getByLabelText("kim")).toBeChecked();
    expect(screen.getByLabelText("guest")).not.toBeChecked();
  });

  describe("a report started by hand", () => {
    beforeEach(() => {
      vi.useFakeTimers({ shouldAdvanceTime: true, now: NOW });
    });

    const poll = () => act(() => vi.advanceTimersByTimeAsync(RUN_POLL_MS));

    it("says it is running, then shows the report where the last run is", async () => {
      stubReads();
      const manual = serveManualRun({ state: "idle" });
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      renderWithProviders(<CleanupCard />, [OPEN]);
      await screen.findByText("No run yet.");

      await user.click(screen.getByRole("button", { name: "Run report now" }));

      expect(await screen.findByText(REPORT_RUNNING)).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Running…" })).toBeDisabled();
      expect(manual.modes).toEqual(["report"]);

      await poll();
      expect(screen.getByText(REPORT_RUNNING)).toBeInTheDocument();

      server.use(
        http.get("/api/cleanup/runs", () =>
          HttpResponse.json([{ ...run(1, "report", report(1, 0)), ran_at: NOW_SECS }]),
        ),
      );
      manual.run = { state: "idle" };
      await poll();

      expect(
        await screen.findByText("Today 18:00 · would delete 1 item · 1.0 GB"),
      ).toBeInTheDocument();
      expect(screen.queryByText(REPORT_RUNNING)).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Run report now" })).toBeEnabled();
    });

    it("shows why a run stopped once, under Last run, and tells a screen reader it ended", async () => {
      stubReads();
      const manual = serveManualRun({ state: "running", mode: "report", since: NOW_SECS });
      renderWithProviders(
        <>
          <CleanupCard />
          <Toaster />
        </>,
        [OPEN],
      );
      await screen.findByText(REPORT_RUNNING);

      server.use(http.get("/api/cleanup/runs", () => HttpResponse.json([STOPPED_RUN])));
      manual.run = { state: "idle" };
      await poll();

      expect(
        await screen.findByText("Today 18:00 · stopped: Plex took too long to answer."),
      ).toBeInTheDocument();
      expect(screen.getAllByText(/Plex took too long to answer/)).toHaveLength(1);
      const told = screen.getByText("The report has ended. It shows under Last run.");
      expect(told).toHaveClass("sr-only");
      expect(told.closest("[role=status]")).not.toBeNull();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(document.querySelector("[data-sonner-toast]")).toBeNull();
      expect(screen.getByRole("button", { name: "Run report now" })).toBeEnabled();
    });

    it("says nothing ended when cider forgot the run and recorded none", async () => {
      stubReads();
      const manual = serveManualRun({ state: "running", mode: "report", since: NOW_SECS });
      renderWithProviders(<CleanupCard />);
      await screen.findByText(REPORT_RUNNING);

      manual.run = { state: "idle" };
      await poll();

      await waitFor(() => expect(screen.queryByText(REPORT_RUNNING)).not.toBeInTheDocument());
      expect(screen.queryByText(/has ended/)).not.toBeInTheDocument();
    });

    it("says in the card when a report could not be saved, until the next start", async () => {
      stubReads();
      const manual = serveManualRun({ state: "running", mode: "report", since: NOW_SECS });
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      renderWithProviders(<CleanupCard />, [OPEN]);
      await screen.findByText(REPORT_RUNNING);

      manual.run = UNSAVED;
      await poll();

      const group = screen.getByRole("region", { name: "Watched-media cleanup" });
      expect(await within(group).findByRole("alert")).toHaveTextContent(UNSAVED_LINE);
      expect(screen.queryByText(/has ended/)).not.toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Run report now" }));
      expect(await screen.findByText(REPORT_RUNNING)).toBeInTheDocument();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });

    it("shows a run already going when the page opens, the form closed", async () => {
      stubReads();
      serveManualRun({ state: "running", mode: "report", since: NOW_SECS });
      renderWithProviders(<CleanupCard />);

      expect(await screen.findByText(REPORT_RUNNING)).toBeInTheDocument();
    });

    it("never calls a run that deletes a report", async () => {
      stubReads(DELETE_MODE);
      const manual = serveManualRun({ state: "running", mode: "execute", since: NOW_SECS });
      renderWithProviders(<CleanupCard />);

      expect(
        await screen.findByText(
          "A cleanup is running, started today at 18:00. Its report shows under Last run once it is done.",
        ),
      ).toBeInTheDocument();

      server.use(
        http.get("/api/cleanup/runs", () =>
          HttpResponse.json([{ ...STOPPED_RUN, mode: "execute" }]),
        ),
      );
      manual.run = { state: "idle" };
      await poll();
      expect(
        await screen.findByText("The cleanup has ended. Its report shows under Last run."),
      ).toBeInTheDocument();
    });

    it("reads the state again only while a run is going", async () => {
      stubReads();
      const manual = serveManualRun({ state: "idle" });
      renderWithProviders(<CleanupCard />);
      await screen.findByText("No run yet.");

      await act(() => vi.advanceTimersByTimeAsync(10 * RUN_POLL_MS));

      expect(manual.reads).toBe(1);
    });

    it("keeps a started run shown when a read from before the start answers after it", async () => {
      stubReads();
      const manual = serveManualRun({ state: "idle" });
      const queryClient = testQueryClient();
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      renderWithProviders(<CleanupCard />, [OPEN], { queryClient });
      await screen.findByText("No run yet.");
      let answer: () => void = () => undefined;
      server.use(
        http.get(
          "/api/cleanup/run",
          () =>
            new Promise<Response>((resolve) => {
              answer = () => resolve(HttpResponse.json({ state: "idle" }));
            }),
          { once: true },
        ),
      );
      void queryClient.invalidateQueries({ queryKey: queryKeys.manualCleanupRun() });

      await user.click(screen.getByRole("button", { name: "Run report now" }));
      await screen.findByText(REPORT_RUNNING);
      answer();
      await poll();

      expect(screen.getByText(REPORT_RUNNING)).toBeInTheDocument();
      expect(manual.reads).toBe(2);
    });

    it("shows the run another tab started when the server refuses a second one", async () => {
      stubReads();
      const manual = serveManualRun({ state: "idle" });
      server.use(
        http.post("/api/cleanup/run", () => {
          manual.run = { state: "running", mode: "report", since: NOW_SECS };
          return apiError(409, "conflict", ALREADY_RUNNING);
        }),
      );
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      renderWithProviders(<CleanupCard />, [OPEN]);

      await user.click(await screen.findByRole("button", { name: "Run report now" }));

      expect(await screen.findByText(REPORT_RUNNING)).toBeInTheDocument();
      await waitFor(() => expect(screen.queryByText(ALREADY_RUNNING)).not.toBeInTheDocument());

      manual.run = { state: "idle" };
      await poll();

      expect(await screen.findByRole("button", { name: "Run report now" })).toBeEnabled();
      expect(screen.queryByText(ALREADY_RUNNING)).not.toBeInTheDocument();
    });

    it("says why a report cannot start while the scheduled run is going", async () => {
      stubReads();
      serveManualRun({ state: "idle" });
      server.use(http.post("/api/cleanup/run", () => apiError(409, "conflict", ALREADY_RUNNING)));
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      renderWithProviders(<CleanupCard />, [OPEN]);

      await user.click(await screen.findByRole("button", { name: "Run report now" }));

      expect(await screen.findByRole("alert")).toHaveTextContent(ALREADY_RUNNING);
    });

    it("says when it cannot tell whether a report is running", async () => {
      stubReads();
      server.use(http.get("/api/cleanup/run", () => HttpResponse.error()));
      renderWithProviders(<CleanupCard />);

      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Couldn't check whether a report is running.",
      );
    });
  });

  it("shows the server's sentence in the group when a report runs without Plex", async () => {
    stubReads();
    server.use(http.post("/api/cleanup/run", plexNotConnected));
    const user = userEvent.setup();
    renderWithProviders(<CleanupCard />, [OPEN]);

    await user.click(await screen.findByRole("button", { name: "Run report now" }));
    const group = screen.getByRole("region", { name: "Watched-media cleanup" });
    expect(await within(group).findByRole("alert")).toHaveTextContent(PLEX_NOT_CONNECTED);
  });

  describe("mode", () => {
    it.each([
      ["Off", { ...SETTINGS, enabled: false }],
      ["Report only", SETTINGS],
      ["Delete watched", DELETE_MODE],
    ])("shows %s as the one choice", async (label, settings) => {
      stubReads(settings);
      renderWithProviders(<CleanupCard />, [OPEN]);

      const mode = await screen.findByRole("radiogroup", { name: "Mode" });
      await waitFor(() =>
        expect(within(mode).getByRole("radio", { name: label })).toHaveAttribute(
          "aria-checked",
          "true",
        ),
      );
    });

    it("saves Off as a disabled, report-only row", async () => {
      stubReads(DELETE_MODE);
      const bodies = capturePut();
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await marginInput();
      await user.click(screen.getByRole("radio", { name: "Off" }));
      await user.click(screen.getByRole("button", { name: "Save" }));

      await waitFor(() => expect(bodies).toHaveLength(1));
      expect(bodies[0]).toEqual({ ...BODY, enabled: false, report_only: true });
    });

    it("asks before choosing Delete watched, with the live figures, and saves it once confirmed", async () => {
      stubReads(SETTINGS, [run(1, "report", report(0, 0))]);
      const bodies = capturePut(DELETE_MODE);
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await marginInput();
      await user.click(screen.getByRole("radio", { name: "Delete watched" }));

      const confirm = await screen.findByRole("dialog", {
        name: "Delete watched media every day?",
      });
      expect(confirm).toHaveTextContent(
        "From the next run at 05:00, cider deletes the files of movies and episodes that 2 of the 2 accounts watched, 48 hours after the latest watch.",
      );
      expect(confirm).toHaveTextContent(
        "The last run found nothing to delete. Music is never deleted.",
      );
      await user.click(within(confirm).getByRole("button", { name: "Delete watched" }));

      await waitFor(() =>
        expect(screen.getByRole("radio", { name: "Delete watched" })).toHaveAttribute(
          "aria-checked",
          "true",
        ),
      );
      expect(screen.getByText("Deleted files can't be recovered.")).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(bodies).toHaveLength(1));
      expect(bodies[0]).toEqual({ ...BODY, report_only: false });
    });

    it("says no account is ticked when Delete watched is chosen with none saved or ticked", async () => {
      stubReads({ ...SETTINGS, watch_accounts: [], watch_quorum: 1 });
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await marginInput();
      await user.click(screen.getByRole("radio", { name: "Delete watched" }));

      const confirm = await screen.findByRole("dialog", {
        name: "Delete watched media every day?",
      });
      expect(confirm).toHaveTextContent(
        "No account is ticked, so from the next run at 05:00 cider deletes nothing until you tick the accounts whose watches count.",
      );
      expect(confirm).not.toHaveTextContent(/of the 0 accounts/);
    });

    it("says the last run could not be read when the runs cannot be, and still asks", async () => {
      stubReads();
      server.use(http.get("/api/cleanup/runs", () => apiError(500, "internal", "broken")));
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);
      await marginInput();
      await screen.findByText("broken");

      await user.click(screen.getByRole("radio", { name: "Delete watched" }));

      const confirm = await screen.findByRole("dialog", {
        name: "Delete watched media every day?",
      });
      expect(confirm).toHaveTextContent("The last run could not be read. Music is never deleted.");
      await user.click(within(confirm).getByRole("button", { name: "Delete watched" }));
      await waitFor(() =>
        expect(screen.getByRole("radio", { name: "Delete watched" })).toHaveAttribute(
          "aria-checked",
          "true",
        ),
      );
    });

    it.each([
      [
        "names the last run",
        () => HttpResponse.json([run(1, "report", report(0, 0))]),
        "The last run found nothing to delete. Music is never deleted.",
      ],
      [
        "says that it could not be read",
        () => apiError(500, "internal", "broken"),
        "The last run could not be read. Music is never deleted.",
      ],
    ])(
      "waits for runs still on their way before it asks, then %s",
      async (_end, answer, finding) => {
        let answerRuns: () => void = () => {};
        const asked = new Promise<void>((resolve) => {
          answerRuns = resolve;
        });
        let reads = 0;
        stubReads();
        server.use(
          http.get("/api/cleanup/runs", async () => {
            reads += 1;
            await asked;
            return answer();
          }),
        );
        const user = userEvent.setup();
        renderWithProviders(<CleanupCard />, [OPEN]);
        await marginInput();

        await user.click(screen.getByRole("radio", { name: "Delete watched" }));

        const confirm = await screen.findByRole("dialog", {
          name: "Delete watched media every day?",
        });
        expect(confirm).toHaveAttribute("aria-busy", "true");
        expect(confirm).not.toHaveTextContent("No run has happened yet.");
        expect(within(confirm).getByRole("button", { name: "Confirm" })).toBeDisabled();

        answerRuns();

        expect(await within(confirm).findByText(finding)).toBeInTheDocument();
        expect(within(confirm).getByRole("button", { name: "Delete watched" })).toBeEnabled();
        expect(reads).toBe(1);
      },
    );

    it("keeps the mode when the Delete watched confirm is cancelled", async () => {
      stubReads();
      const bodies = capturePut();
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await marginInput();
      await user.click(screen.getByRole("radio", { name: "Delete watched" }));
      const confirm = await screen.findByRole("dialog");
      expect(confirm).toHaveTextContent("No run has happened yet.");
      await user.click(within(confirm).getByRole("button", { name: "Cancel" }));

      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      expect(screen.getByRole("radio", { name: "Report only" })).toHaveAttribute(
        "aria-checked",
        "true",
      );
      expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument();
      expect(bodies).toHaveLength(0);
    });

    it("saves a stored Delete watched without asking again", async () => {
      stubReads(DELETE_MODE);
      const bodies = capturePut(DELETE_MODE);
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      await user.clear(margin);
      await user.type(margin, "24");
      await user.click(screen.getByRole("button", { name: "Save" }));

      await waitFor(() => expect(bodies).toHaveLength(1));
      expect(bodies[0]).toEqual({ ...BODY, report_only: false, margin_hours: 24 });
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    it("refuses to keep Delete watched once it was turned off elsewhere", async () => {
      stubReads(DELETE_MODE);
      const bodies = capturePut(DELETE_MODE);
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      server.use(http.get("/api/cleanup", () => HttpResponse.json(SETTINGS)));
      await user.clear(margin);
      await user.type(margin, "24");
      await user.click(screen.getByRole("button", { name: "Save" }));

      expect(
        await screen.findByText(
          "Cleanup was switched to Report only elsewhere. Discard to load it, then choose Delete watched again.",
        ),
      ).toHaveAttribute("role", "alert");
      expect(bodies).toHaveLength(0);

      await user.click(screen.getByRole("button", { name: "Discard" }));
      await waitFor(() =>
        expect(screen.getByRole("radio", { name: "Report only" })).toHaveAttribute(
          "aria-checked",
          "true",
        ),
      );
    });

    it("refuses a later save into Delete watched once a saved one was turned off elsewhere", async () => {
      let stored = SETTINGS;
      stubReads();
      server.use(http.get("/api/cleanup", () => HttpResponse.json(stored)));
      const bodies: Record<string, unknown>[] = [];
      server.use(
        http.put("/api/cleanup", async ({ request }) => {
          bodies.push(putBody.parse(await request.json()));
          stored = DELETE_MODE;
          return HttpResponse.json(DELETE_MODE);
        }),
      );
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      await user.click(screen.getByRole("radio", { name: "Delete watched" }));
      const confirm = await screen.findByRole("dialog");
      await user.click(within(confirm).getByRole("button", { name: "Delete watched" }));
      await user.click(await screen.findByRole("button", { name: "Save" }));
      await waitFor(() => expect(bodies).toHaveLength(1));
      await waitFor(() =>
        expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument(),
      );

      // Another tab turns cleanup back to Report only; this form still shows Delete watched.
      stored = SETTINGS;
      // The save closed the form; Edit opens it again.
      expect(margin).not.toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Edit cleanup" }));
      const reopened = await marginInput();
      await user.clear(reopened);
      await user.type(reopened, "24");
      await user.click(screen.getByRole("button", { name: "Save" }));

      expect(
        await screen.findByText(
          "Cleanup was switched to Report only elsewhere. Discard to load it, then choose Delete watched again.",
        ),
      ).toHaveAttribute("role", "alert");
      expect(bodies).toHaveLength(1);
    });

    it.each([
      ["choosing another mode", "radio", "Report only"],
      ["a discard", "button", "Discard"],
    ])(
      "refuses a save into Delete watched over a turn-off elsewhere once %s took its confirm back",
      async (_way, role, name) => {
        let stored = SETTINGS;
        stubReads();
        server.use(http.get("/api/cleanup", () => HttpResponse.json(stored)));
        const bodies: Record<string, unknown>[] = [];
        server.use(
          http.put("/api/cleanup", async ({ request }) => {
            bodies.push(putBody.parse(await request.json()));
            return HttpResponse.json(stored);
          }),
        );
        const queryClient = testQueryClient();
        const user = userEvent.setup();
        renderWithProviders(<CleanupCard />, [OPEN], { queryClient });

        const margin = await marginInput();
        await user.click(screen.getByRole("radio", { name: "Delete watched" }));
        const confirm = await screen.findByRole("dialog");
        await user.click(within(confirm).getByRole("button", { name: "Delete watched" }));
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
        await user.click(screen.getByRole(role, { name }));
        await waitFor(() =>
          expect(screen.queryByRole("button", { name: "Save" })).not.toBeInTheDocument(),
        );

        // Another tab turns Delete watched on, and this clean form takes it as its baseline.
        stored = DELETE_MODE;
        await queryClient.invalidateQueries({ queryKey: queryKeys.cleanupSettings() });
        await waitFor(() =>
          expect(screen.getByRole("radio", { name: "Delete watched" })).toHaveAttribute(
            "aria-checked",
            "true",
          ),
        );

        // The other tab turns it off again; this form saves an unrelated edit.
        stored = SETTINGS;
        await user.clear(margin);
        await user.type(margin, "24");
        await user.click(screen.getByRole("button", { name: "Save" }));

        expect(
          await screen.findByText(
            "Cleanup was switched to Report only elsewhere. Discard to load it, then choose Delete watched again.",
          ),
        ).toHaveAttribute("role", "alert");
        expect(bodies).toEqual([]);
      },
    );

    it("keeps the Delete watched confirm through a failed save", async () => {
      stubReads();
      const bodies: Record<string, unknown>[] = [];
      server.use(
        http.put("/api/cleanup", async ({ request }) => {
          bodies.push(putBody.parse(await request.json()));
          return bodies.length === 1
            ? apiError(500, "internal", "The disk is full.")
            : HttpResponse.json(DELETE_MODE);
        }),
      );
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await marginInput();
      await user.click(screen.getByRole("radio", { name: "Delete watched" }));
      const confirm = await screen.findByRole("dialog");
      await user.click(within(confirm).getByRole("button", { name: "Delete watched" }));
      await user.click(await screen.findByRole("button", { name: "Save" }));
      expect(await screen.findByText("The disk is full.")).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(bodies).toHaveLength(2));
      expect(bodies[1]).toEqual({ ...BODY, report_only: false });
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  describe("save bar", () => {
    it("shows only while the form is dirty, and Discard puts the saved values back", async () => {
      stubReads();
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
      await user.clear(margin);
      await user.type(margin, "24");
      expect(screen.getByText("Unsaved changes")).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Discard" }));
      expect(margin).toHaveValue("48");
      expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
    });

    it("says Saving while the save runs, with Save and Discard held", async () => {
      stubReads();
      let answer: () => void = () => undefined;
      server.use(
        http.put(
          "/api/cleanup",
          () =>
            new Promise<Response>((resolve) => {
              answer = () => resolve(HttpResponse.json({ ...SETTINGS, margin_hours: 24 }));
            }),
        ),
      );
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      await user.clear(margin);
      await user.type(margin, "24");
      await user.click(screen.getByRole("button", { name: "Save" }));

      expect(await screen.findByText("Saving…")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
      expect(screen.getByRole("button", { name: "Discard" })).toBeDisabled();
      answer();
      await waitFor(() => expect(screen.queryByText("Saving…")).not.toBeInTheDocument());
    });

    it("keeps a refused save's message in the bar, with the form still dirty", async () => {
      stubReads();
      server.use(http.put("/api/cleanup", () => apiError(400, "invalid", "No such account: 9")));
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      const margin = await marginInput();
      await user.clear(margin);
      await user.type(margin, "24");
      await user.click(screen.getByRole("button", { name: "Save" }));

      const alert = await screen.findByText("No such account: 9");
      expect(alert.closest('[data-slot="save-bar"]')).not.toBeNull();
      expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
    });
  });

  it("asks before navigating away from unsaved changes", async () => {
    stubReads();
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <CleanupCard />
        <Link to="/elsewhere">Leave</Link>
      </>,
      [OPEN],
    );

    const margin = await marginInput();
    await user.type(margin, "1");
    await user.click(screen.getByRole("link", { name: "Leave" }));

    const prompt = await screen.findByRole("dialog", { name: "Discard unsaved changes?" });
    expect(within(prompt).getByText(/Watched-media cleanup/)).toBeInTheDocument();
  });

  describe("last run", () => {
    it("says when the last run ran and what it did", async () => {
      stubReads(makeCleanupPolicy(), makeCleanupRuns(NOW));
      renderWithProviders(<CleanupCard />, [OPEN]);

      expect(await screen.findByText("Today 05:00 · deleted nothing")).toBeInTheDocument();
    });

    it("keeps the report behind View report, capped with the rest counted", async () => {
      stubReads(SETTINGS, [run(1, "report", report(55, 5))]);
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      expect(
        await screen.findByText("Today 17:00 · would delete 60 items · 60.0 GB"),
      ).toBeInTheDocument();
      expect(screen.queryByText(/Movie 1 ·/)).not.toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "View report" }));
      expect(screen.getByText("Movie 1 · 1.0 GB")).toBeInTheDocument();
      expect(screen.getAllByRole("listitem")).toHaveLength(50);
      expect(screen.getByText("and 10 more")).toBeInTheDocument();
    });

    it("names a reported episode by its unpadded code", async () => {
      const body = report(0, 0);
      const episode = {
        series_id: 1,
        series_title: "Show",
        season: 2,
        episode: 5,
        bytes: 1_000_000_000,
        file_deleted: true,
      };
      stubReads(SETTINGS, [run(1, "report", { ...body, episodes: [episode] })]);
      const user = userEvent.setup();
      renderWithProviders(<CleanupCard />, [OPEN]);

      await user.click(await screen.findByRole("button", { name: "View report" }));
      expect(screen.getByRole("listitem")).toHaveTextContent(/^Show S2E5$/);
    });

    it("drops View report when the runs can no longer be read", async () => {
      stubReads(SETTINGS, [run(1, "report", report(1, 0))]);
      const queryClient = testQueryClient();
      renderWithProviders(<CleanupCard />, [OPEN], { queryClient });
      expect(await screen.findByRole("button", { name: "View report" })).toBeInTheDocument();

      server.use(
        http.get("/api/cleanup/runs", () =>
          apiError(500, "internal", "The runs could not be read."),
        ),
      );
      await queryClient.invalidateQueries({ queryKey: queryKeys.cleanupRuns() });

      expect(await screen.findByText("The runs could not be read.")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "View report" })).not.toBeInTheDocument();
    });

    it("says when no run has happened yet", async () => {
      stubReads();
      renderWithProviders(<CleanupCard />, [OPEN]);

      expect(await screen.findByText("No run yet.")).toBeInTheDocument();
    });
  });
});

describe("CleanupSummaryRow below lg", () => {
  it("reads the stored policy alone, so no visit to Library asks Plex", async () => {
    // A read of the runs or the accounts has no answer here, which fails the test.
    server.use(http.get("/api/cleanup", () => HttpResponse.json(SETTINGS)));
    renderWithProviders(<CleanupSummaryRow />);

    const row = await screen.findByRole("link", { name: /^Report only/ });
    expect(row).toHaveTextContent("Report only Daily 05:00 · 2 of 2 accounts");
    expect(row).toHaveAttribute("href", "/admin/settings/library/cleanup");
  });
});

describe("CleanupPage below lg", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("pushes cleanup on its own page with the phone's labels and Run report now at its end", async () => {
    stubReads(makeCleanupPolicy(), makeCleanupRuns(NOW));
    server.use(
      http.get("/api/cleanup/accounts", () =>
        HttpResponse.json(makeCleanupPolicy().watch_accounts),
      ),
    );
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/cleanup" element={<CleanupPage />} />
      </Routes>,
      ["/admin/settings/library/cleanup"],
    );

    expect(await screen.findByRole("heading", { level: 1, name: "Cleanup" })).toBeInTheDocument();
    expect(await screen.findByRole("radio", { name: "Delete" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    expect(screen.getByText("5 of 5")).toBeInTheDocument();
    expect(screen.getByText("Hours after the last watch")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run report now" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Today at 05:00/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    expect(screen.getByText("Today at 05:00 · deleted nothing")).toBeInTheDocument();
    expect(screen.getByText("Nothing deleted in the last 20 days")).toBeInTheDocument();
  });

  it("says a report is running, then why it stopped, once, and that one was not saved", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: NOW });
    stubReads();
    const manual = serveManualRun({ state: "idle" });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/cleanup" element={<CleanupPage />} />
      </Routes>,
      ["/admin/settings/library/cleanup"],
    );

    await user.click(await screen.findByRole("button", { name: "Run report now" }));
    expect(await screen.findByText(REPORT_RUNNING)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Running…" })).toBeDisabled();

    server.use(http.get("/api/cleanup/runs", () => HttpResponse.json([STOPPED_RUN])));
    manual.run = { state: "idle" };
    await act(() => vi.advanceTimersByTimeAsync(RUN_POLL_MS));

    expect(
      await screen.findByText("Today at 18:00 · stopped: Plex took too long to answer."),
    ).toBeInTheDocument();
    expect(screen.getAllByText(/Plex took too long to answer/)).toHaveLength(1);
    expect(screen.getByText("The report has ended. It shows under Last run.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Run report now" }));
    await screen.findByText(REPORT_RUNNING);
    manual.run = UNSAVED;
    await act(() => vi.advanceTimersByTimeAsync(RUN_POLL_MS));

    expect(await screen.findByRole("alert")).toHaveTextContent(UNSAVED_LINE);
    expect(screen.getByRole("button", { name: "Run report now" })).toBeEnabled();
  });

  it("states the server's bar for the saved accounts, and asks for a save once they change", async () => {
    stubReads();
    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/cleanup" element={<CleanupPage />} />
      </Routes>,
      ["/admin/settings/library/cleanup"],
    );

    expect(
      await screen.findByText(
        "An item is deleted once 2 of these 2 accounts have watched it, 48 hours after the latest of those watches.",
      ),
    ).toBeInTheDocument();

    await user.click(screen.getByLabelText("alex"));

    expect(
      screen.getByText("Save to see how many of these 3 accounts must have watched an item."),
    ).toBeInTheDocument();
  });

  it("asks for a save before stating the bar when only the rule changed", async () => {
    stubReads(FIVE_AT_HALF);
    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/cleanup" element={<CleanupPage />} />
      </Routes>,
      ["/admin/settings/library/cleanup"],
    );

    expect(
      await screen.findByText(
        "An item is deleted once 3 of these 5 accounts have watched it, 48 hours after the latest of those watches.",
      ),
    ).toBeInTheDocument();

    await user.click(screen.getByRole("radio", { name: "Any two" }));

    expect(
      screen.getByText("Save to see how many of these 5 accounts must have watched an item."),
    ).toBeInTheDocument();
  });

  it("saves Any two and states the server's bar for it", async () => {
    stubReads(FIVE_AT_HALF);
    let stored = FIVE_AT_HALF;
    const bodies: Record<string, unknown>[] = [];
    server.use(
      http.get("/api/cleanup", () => HttpResponse.json(stored)),
      http.put("/api/cleanup", async ({ request }) => {
        bodies.push(putBody.parse(await request.json()));
        stored = FIVE_ANY_TWO;
        return HttpResponse.json(stored);
      }),
    );
    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/cleanup" element={<CleanupPage />} />
      </Routes>,
      ["/admin/settings/library/cleanup"],
    );

    expect(
      await screen.findByText(
        "The bar is half the ticked accounts, rounded up, and never fewer than 2 unless you tick only one.",
      ),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("radio", { name: "Any two" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(
      await screen.findByText(
        "An item is deleted once 2 of these 5 accounts have watched it, 48 hours after the latest of those watches.",
      ),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        "Any 2 of the ticked accounts are enough, or the one account when you tick only one.",
      ),
    ).toBeInTheDocument();
    expect(bodies).toEqual([
      { ...BODY, watch_accounts: FIVE_AT_HALF.watch_accounts, watch_quorum_rule: "any_two" },
    ]);
  });
});
