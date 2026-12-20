import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { ApplyCutoffView, DownloadSettingsView, ReconcileSettingsView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { AfterDownloadGroup } from "@/routes/admin/settings/groups/AfterDownloadGroup";
import { apiError } from "@/test/fixtures";

const REMOVE_IMPORTED = "Remove downloads after they are imported";
const UNMONITOR = "Stop searching once upgrades are done";
const REMOVE_FAILED = "Remove failed downloads from the client";
const APPLY = "Apply now";
const APPLY_PATH = "/api/download-settings/apply-cutoff";

const COUNTS: ApplyCutoffView = {
  sweep_id: null,
  movies: 1,
  episodes: 6,
  seasons: 0,
  albums: 512,
};

const DOWNLOADS: DownloadSettingsView = {
  unmonitor_at_cutoff: true,
  updated_at: null,
};

const DOWNLOADS_OFF: DownloadSettingsView = { ...DOWNLOADS, unmonitor_at_cutoff: false };

const RECONCILE: ReconcileSettingsView = {
  reconcile_enabled: true,
  reconcile_interval_secs: 60,
  orphan_sweep_interval_secs: 3600,
  orphan_tmp_min_age_secs: 3600,
  removal_grace_secs: 300,
  soulseek_removal_grace_secs: 600,
  stall_ttl_secs: 7200,
  remove_failed_from_client: false,
  updated_at: 1700000000,
};

interface Backend<T> {
  row: T;
  log: string[];
  puts: Array<Record<string, unknown>>;
}

function serveRow<T extends object>(
  path: string,
  initial: T,
  put: (body: Record<string, unknown>) => Response | null = () => null,
): Backend<T> {
  const backend: Backend<T> = { row: initial, log: [], puts: [] };
  server.use(
    http.get(path, () => {
      backend.log.push("GET");
      return HttpResponse.json(backend.row);
    }),
    http.put(path, async ({ request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      backend.log.push("PUT");
      backend.puts.push(body);
      const override = put(body);
      if (override) {
        return override;
      }
      backend.row = { ...backend.row, ...body };
      return HttpResponse.json(backend.row);
    }),
  );
  return backend;
}

function renderGroup() {
  renderWithProviders(
    <>
      <AfterDownloadGroup />
      <Toaster />
    </>,
  );
}

function serveApply(
  dryRun: ApplyCutoffView,
  apply: () => Response = () => HttpResponse.json({ ...dryRun, sweep_id: "0f1e2d3c4b5a6978" }),
): string[] {
  const calls: string[] = [];
  server.use(
    http.post(APPLY_PATH, ({ request }) => {
      const mode = new URL(request.url).searchParams.get("dry_run") ?? "absent";
      calls.push(mode);
      return mode === "true" ? HttpResponse.json(dryRun) : apply();
    }),
  );
  return calls;
}

async function applyButton(): Promise<HTMLElement> {
  const button = await screen.findByRole("button", { name: APPLY });
  await waitFor(() => expect(button).toBeEnabled());
  return button;
}

async function loaded(name: string, checked: boolean): Promise<HTMLElement> {
  const toggle = await screen.findByRole("switch", { name });
  await waitFor(() => expect(toggle).toBeEnabled());
  expect(toggle).toHaveAttribute("aria-checked", String(checked));
  return toggle;
}

describe("AfterDownloadGroup", () => {
  beforeEach(() => {
    stubDesktop();
    serveApply(COUNTS);
  });

  it("counts what is done without updating the switch while Apply now renders", async () => {
    const errors = vi.spyOn(console, "error");
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    renderGroup();

    await applyButton();
    const updatesWhileRendering = errors.mock.calls.filter(([message]) =>
      String(message).includes("Cannot update a component"),
    );
    errors.mockRestore();
    expect(updatesWhileRendering).toEqual([]);
  });

  it("offers no switch for removing imported downloads", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    renderGroup();

    await loaded(UNMONITOR, true);
    await loaded(REMOVE_FAILED, false);
    expect(screen.queryByRole("switch", { name: REMOVE_IMPORTED })).not.toBeInTheDocument();
  });

  it.each([
    {
      path: "/api/download-settings",
      row: DOWNLOADS_OFF,
      name: UNMONITOR,
      otherPath: "/api/reconcile-settings",
      otherRow: RECONCILE,
      otherName: REMOVE_FAILED,
    },
    {
      path: "/api/reconcile-settings",
      row: RECONCILE,
      name: REMOVE_FAILED,
      otherPath: "/api/download-settings",
      otherRow: DOWNLOADS_OFF,
      otherName: UNMONITOR,
    },
  ])(
    "keeps '$name' disabled until its row loads",
    async ({ path, row, name, otherPath, otherRow, otherName }) => {
      let open: () => void = () => {};
      const gate = new Promise<void>((resolve) => {
        open = resolve;
      });
      server.use(
        http.get(path, async () => {
          await gate;
          return HttpResponse.json(row);
        }),
      );
      serveRow(otherPath, otherRow);
      renderGroup();

      await loaded(otherName, false);
      expect(screen.getByRole("switch", { name })).toBeDisabled();

      open();
      await loaded(name, false);
    },
  );

  it("unmonitoring at the cutoff saves on toggle, re-reading the row first, with an undo toast", async () => {
    const downloads = serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    const user = userEvent.setup();
    renderGroup();

    await user.click(await loaded(UNMONITOR, true));

    expect(await screen.findByText(`${UNMONITOR}: off`)).toBeInTheDocument();
    expect(downloads.puts).toEqual([{ unmonitor_at_cutoff: false }]);
    expect(downloads.log.slice(0, 3)).toEqual(["GET", "GET", "PUT"]);
  });

  it("removing failed downloads echoes the freshly read row's seven other fields", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    const reconcile = serveRow("/api/reconcile-settings", RECONCILE);
    const user = userEvent.setup();
    renderGroup();

    const toggle = await loaded(REMOVE_FAILED, false);
    // Another tab changed a hidden field after this page loaded the row.
    reconcile.row = { ...reconcile.row, stall_ttl_secs: 900 };
    await user.click(toggle);

    await waitFor(() => expect(reconcile.puts).toHaveLength(1));
    expect(reconcile.puts[0]).toEqual({
      reconcile_enabled: true,
      reconcile_interval_secs: 60,
      orphan_sweep_interval_secs: 3600,
      orphan_tmp_min_age_secs: 3600,
      removal_grace_secs: 300,
      soulseek_removal_grace_secs: 600,
      stall_ttl_secs: 900,
      remove_failed_from_client: true,
    });
  });

  it.each([
    {
      path: "/api/download-settings",
      row: DOWNLOADS_OFF,
      name: UNMONITOR,
      message: "Couldn't load the download settings.",
      otherPath: "/api/reconcile-settings",
      otherRow: RECONCILE,
    },
    {
      path: "/api/reconcile-settings",
      row: RECONCILE,
      name: REMOVE_FAILED,
      message: "Couldn't load the failed-download settings.",
      otherPath: "/api/download-settings",
      otherRow: DOWNLOADS_OFF,
    },
  ])(
    "shows a '$name' load failure with a retry and never writes the row",
    async ({ path, row, name, message, otherPath, otherRow }) => {
      serveRow(otherPath, otherRow);
      let put = false;
      server.use(
        http.get(path, () => apiError(503, "unavailable", "down")),
        http.put(path, () => {
          put = true;
          return HttpResponse.json(row);
        }),
      );
      const user = userEvent.setup();
      renderGroup();

      expect(await screen.findByText(message)).toHaveAttribute("role", "alert");
      expect(screen.queryByRole("switch", { name })).not.toBeInTheDocument();
      expect(screen.getAllByText(message)).toHaveLength(1);
      // The failure sits in its row under the setting's name, not in a card of its own.
      expect(screen.getByText(name)).toBeInTheDocument();
      expect(screen.queryByText("Something went wrong")).not.toBeInTheDocument();

      serveRow(path, row);
      await user.click(screen.getByRole("button", { name: "Retry" }));
      await loaded(name, false);
      expect(put).toBe(false);
    },
  );

  it.each([
    {
      path: "/api/download-settings",
      row: DOWNLOADS_OFF,
      name: UNMONITOR,
      otherPath: "/api/reconcile-settings",
      otherRow: RECONCILE,
    },
    {
      path: "/api/reconcile-settings",
      row: RECONCILE,
      name: REMOVE_FAILED,
      otherPath: "/api/download-settings",
      otherRow: DOWNLOADS,
    },
  ])(
    "keeps '$name' on the saved value when the reload after a save fails",
    async ({ path, row, name, otherPath, otherRow }) => {
      serveRow(otherPath, otherRow);
      const backend = serveRow(path, row);
      const user = userEvent.setup();
      renderGroup();

      const toggle = await loaded(name, false);
      let reads = 0;
      server.use(
        http.get(path, () => {
          reads += 1;
          return reads === 1
            ? HttpResponse.json(backend.row)
            : apiError(503, "unavailable", "down");
        }),
      );
      await user.click(toggle);

      expect(await screen.findByText("Saved")).toBeInTheDocument();
      expect(reads).toBe(2);
      expect(backend.puts).toHaveLength(1);
      expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
      expect(screen.getByRole("switch", { name })).toHaveAttribute("aria-checked", "true");
    },
  );

  it("surfaces a rejected save and shows the stored value again", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE, () =>
      apiError(400, "invalid", "Rejected policy"),
    );
    const user = userEvent.setup();
    renderGroup();

    await user.click(await loaded(REMOVE_FAILED, false));

    expect(await screen.findByText("Couldn't save: Rejected policy")).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: REMOVE_FAILED })).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("shows the dry run's count in the row, then confirms with it and applies", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    const calls = serveApply(COUNTS);
    const user = userEvent.setup();
    renderGroup();

    expect(
      await screen.findByText("7 movies and episodes and 512 albums are done already"),
    ).toBeInTheDocument();
    expect(calls).toEqual(["true"]);
    await user.click(await applyButton());

    const dialog = await screen.findByRole("dialog", { name: "Stop searching these?" });
    expect(
      within(dialog).getByText(
        "cider stops watching 7 movies and episodes, 512 albums, which already have the best quality you asked for.",
      ),
    ).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Stop searching" }));

    expect(await screen.findByText("Unmonitored 7 movies and episodes, 512 albums")).toBeVisible();
    expect(
      screen.getByText(
        "Sweep 0f1e2d3c4b5a6978: examples/sql/undo-cutoff-sweep.sql in cider's source undoes it by this id.",
      ),
    ).toBeInTheDocument();
    expect(calls).toContain("false");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("changes nothing when the confirm is cancelled", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    const calls = serveApply({ ...COUNTS, movies: 1, episodes: 0, seasons: 2, albums: 1 });
    const user = userEvent.setup();
    renderGroup();

    expect(
      await screen.findByText("1 movie, 2 seasons and 1 album are done already"),
    ).toBeInTheDocument();
    await user.click(await applyButton());
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(calls).toEqual(["true"]);
  });

  it("says nothing is done yet, and offers no apply, when the dry run counts none", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    serveApply({ ...COUNTS, movies: 0, episodes: 0, albums: 0 });
    renderGroup();

    expect(await screen.findByText("Nothing is done yet")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: APPLY })).toBeNull();
  });

  it("says one title is done already in the singular", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    serveApply({ ...COUNTS, movies: 1, episodes: 0, albums: 0 });
    renderGroup();

    expect(await screen.findByText("1 movie is done already")).toBeInTheDocument();
  });

  it("keeps a refused apply in the dialog", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    serveApply(COUNTS, () => apiError(409, "conflict", "turn on the switch first"));
    const user = userEvent.setup();
    renderGroup();

    await user.click(await applyButton());
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "Stop searching" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("turn on the switch first");
  });

  it("shows a failed count under the row", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    serveApply(COUNTS);
    server.use(http.post(APPLY_PATH, () => apiError(500, "internal", "library is locked")));
    renderGroup();

    expect(await screen.findByRole("alert")).toHaveTextContent("library is locked");
    expect(screen.queryByRole("button", { name: APPLY })).toBeNull();
  });

  it("shows neither the count nor Apply now while the switch is off", async () => {
    serveRow("/api/download-settings", { ...DOWNLOADS, unmonitor_at_cutoff: false });
    serveRow("/api/reconcile-settings", RECONCILE);
    const calls = serveApply(COUNTS);
    renderGroup();

    await loaded(UNMONITOR, false);

    expect(screen.queryByRole("button", { name: APPLY })).toBeNull();
    expect(screen.queryByText(/done already/)).toBeNull();
    expect(screen.queryByText(/Turn on/)).toBeNull();
    expect(calls).toEqual([]);
  });

  it("names the switch's consequence by the Quality page's Upgrade until", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    renderGroup();

    const toggle = await loaded(UNMONITOR, true);
    expect(toggle).toHaveAccessibleDescription(
      "A title stops being searched when it reaches its profile's “Upgrade until” quality.",
    );
    expect(screen.queryByText(/[Uu]nmonitor|cutoff/)).toBeNull();
  });

  it("counts and offers the apply with no quality-backfill request", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    const calls = serveApply(COUNTS);
    renderGroup();

    await applyButton();
    expect(
      screen.getByText("7 movies and episodes and 512 albums are done already"),
    ).toBeInTheDocument();
    expect(calls).toEqual(["true"]);
  });
});

describe("AfterDownloadGroup below lg", () => {
  it("words the rows as the phone draws them, and applies from the row", async () => {
    serveRow("/api/download-settings", DOWNLOADS);
    serveRow("/api/reconcile-settings", RECONCILE);
    serveApply(COUNTS);
    const user = userEvent.setup();
    renderGroup();

    await loaded(UNMONITOR, true);
    await loaded("Remove failed downloads", false);
    const row = await screen.findByRole("button", { name: /^Apply now/ });
    expect(row).toHaveTextContent("7 movies and episodes, 512 albums");
    await user.click(row);

    expect(
      await screen.findByRole("dialog", { name: "Stop searching these?" }),
    ).toBeInTheDocument();
  });

  it("drops the Apply now row while the switch is off", async () => {
    serveRow("/api/download-settings", DOWNLOADS_OFF);
    serveRow("/api/reconcile-settings", RECONCILE);
    const calls = serveApply(COUNTS);
    renderGroup();

    await loaded(UNMONITOR, false);
    expect(screen.queryByRole("button", { name: /^Apply now/ })).toBeNull();
    expect(screen.queryByText("Apply now")).toBeNull();
    expect(calls).toEqual([]);
  });
});
