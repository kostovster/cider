// The step is appended to the wizard flow, is skippable, and NEVER blocks completion (completion is the one-way setup latch, orthogonal to any per-step flag).
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeSetupStatus } from "@/test/fixtures";
import { SetupWizardGate } from "@/components/blocks/setup-wizard";
import { useUiStore } from "@/store";

const IDLE_SCAN = {
  state: "idle",
  total_seen: 0,
  confident: 0,
  needs_review: 0,
  no_match: 0,
  started_at: null,
  finished_at: null,
  error: null,
  updated_at: null,
  deferred: 0,
  waiting_on: null,
  roots: [],
};

const RUNNING_SCAN = {
  state: "running",
  total_seen: 412,
  confident: 374,
  needs_review: 38,
  no_match: 0,
  started_at: 1_700_000_000,
  finished_at: null,
  error: null,
  updated_at: 1_700_000_100,
  deferred: 0,
  waiting_on: null,
  roots: [],
};

const COMPLETED_SCAN = {
  state: "completed",
  total_seen: 450,
  confident: 412,
  needs_review: 38,
  no_match: 0,
  started_at: 1_700_000_000,
  finished_at: 1_700_000_500,
  error: null,
  updated_at: 1_700_000_500,
  deferred: 0,
  waiting_on: null,
  roots: [],
};

const ALL_PREREQS_DONE = {
  has_root_folder: true,
  has_download_client: true,
  has_indexer: true,
  has_metadata_provider: true,
  has_titles: true,
};

function renderWizard() {
  return renderWithProviders(
    <SetupWizardGate>
      <div>home content</div>
    </SetupWizardGate>,
    ["/admin"],
  );
}

describe("SetupWizardGate — scan step", () => {
  beforeEach(() => {
    useUiStore.setState({ addTitleModal: null });
  });
  afterEach(() => {
    useUiStore.setState({ addTitleModal: null });
  });

  it("renders the scan step as a sixth wizard step", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
    );
    renderWizard();

    await screen.findByText("Welcome to cider");
    expect(screen.getAllByRole("listitem")).toHaveLength(6);
  });

  it("updates the wizard header copy for the added step", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
    );
    renderWizard();

    expect(await screen.findByText(/Six steps/i)).toBeInTheDocument();
  });

  it("embeds the shared ScanPanel in the scan step", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
    );
    renderWizard();

    expect(await screen.findByTestId("scan-panel")).toBeInTheDocument();
  });

  it("keeps the scan step's start button the primary default, unlike the settings card", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
    );
    renderWizard();

    expect(await screen.findByRole("button", { name: "Scan my library" })).toHaveAttribute(
      "data-variant",
      "default",
    );
  });

  it("keeps the scan step's start control after the scan completed", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(COMPLETED_SCAN)),
    );
    renderWizard();

    const step = (await screen.findByText("Scan your library")).closest("li") as HTMLElement;
    expect(await within(step).findByRole("button", { name: "Scan again" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
    expect(within(step).getByText("Done")).toBeInTheDocument();
  });

  it("sizes the scan step's start button to its label, like every other step's action", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(COMPLETED_SCAN)),
    );
    renderWizard();

    expect(
      await screen.findByRole("button", { name: "Scan again" }),
      "the start button is as wide as its label, not the step",
    ).toHaveClass("self-start");
  });

  it("starts a scan from the step's button (POST /api/library/scan)", async () => {
    const user = userEvent.setup();
    let posted = false;
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
      http.post("/api/library/scan", () => {
        posted = true;
        return HttpResponse.json(RUNNING_SCAN);
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Scan my library" }));
    await waitFor(() => expect(posted).toBe(true));
  });

  it("shows live progress counts while a scan runs", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(RUNNING_SCAN)),
    );
    renderWizard();

    expect(await screen.findByText(/412/)).toBeInTheDocument();
  });

  it("names the provider a stalled scan is waiting on", async () => {
    // The wizard step embeds the same panel, so the deferral surfaces on
    // first run too — where a silent provider is most likely (keys just entered).
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () =>
        HttpResponse.json({
          ...RUNNING_SCAN,
          deferred: 2,
          waiting_on: "series metadata provider: rate limited",
        }),
      ),
    );
    renderWizard();

    expect(await screen.findByText(/series metadata provider: rate limited/i)).toBeInTheDocument();
    expect(await screen.findByText(/still waiting after 2 checks/i)).toBeInTheDocument();
  });

  it("advances the wizard without starting a scan when skipped", async () => {
    const user = userEvent.setup();
    let scanPosts = 0;
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus())),
      http.get("/api/library/scan", () => HttpResponse.json(IDLE_SCAN)),
      http.put("/api/setup/status", () =>
        HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
      ),
      http.post("/api/library/scan", () => {
        scanPosts += 1;
        return HttpResponse.json(RUNNING_SCAN);
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Skip for now" }));

    await screen.findByText("home content");
    expect(scanPosts).toBe(0);
  });

  it("finishes the wizard even while a scan is running", async () => {
    const user = userEvent.setup();
    let puts = 0;
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus(ALL_PREREQS_DONE))),
      http.get("/api/library/scan", () => HttpResponse.json(RUNNING_SCAN)),
      http.put("/api/setup/status", () => {
        puts += 1;
        return HttpResponse.json(
          makeSetupStatus({ ...ALL_PREREQS_DONE, completed_at: 1_700_000_000 }),
        );
      }),
    );
    renderWizard();

    await user.click(await screen.findByRole("button", { name: "Finish setup" }));

    await screen.findByText("home content");
    expect(puts).toBe(1);
  });

  it("emphasizes Finish once every step including the scan is done", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus(ALL_PREREQS_DONE))),
      http.get("/api/library/scan", () => HttpResponse.json(COMPLETED_SCAN)),
    );
    renderWizard();

    const finish = await screen.findByRole("button", { name: "Finish setup" });
    await waitFor(() => expect(finish).toHaveClass("bg-primary"));
  });

  it("is not done while the finished scan did not find a folder, and names it", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus(ALL_PREREQS_DONE))),
      http.get("/api/library/scan", () =>
        HttpResponse.json({
          ...COMPLETED_SCAN,
          roots: [
            {
              path: "/mnt/media/movies",
              media_type: "movies",
              walk: { phase: "not_found" },
              done: 0,
              total: 0,
            },
          ],
        }),
      ),
    );
    renderWizard();

    expect(
      await screen.findByText("/mnt/media/movies was not found, so it was not scanned."),
    ).toBeInTheDocument();
    const step = screen.getByText("Scan your library").closest("li") as HTMLElement;
    expect(within(step).queryByText("Done")).toBeNull();
    expect(screen.getByRole("button", { name: "Finish setup" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
  });

  it("a finished wizard has one primary action (Finish setup)", async () => {
    server.use(
      http.get("/api/setup/status", () => HttpResponse.json(makeSetupStatus(ALL_PREREQS_DONE))),
      http.get("/api/library/scan", () => HttpResponse.json(COMPLETED_SCAN)),
    );
    renderWizard();

    await screen.findByRole("button", { name: "Scan again" });
    const primary = screen
      .getAllByRole("button")
      .filter((button) => button.getAttribute("data-variant") === "default")
      .map((button) => button.textContent?.trim());
    expect(primary, "every step is done, so only Finish setup stays primary").toEqual([
      "Finish setup",
    ]);
  });
});
