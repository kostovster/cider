import { describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http } from "msw";

import type { QueueItemView } from "@/lib/api";
import { QueueRow, StuckGrabRow } from "@/components/blocks/queue-row";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeQueueItem, makeStuckGrab } from "@/test/fixtures";

const MEGABYTE = 1_000_000;

function renderRow(item: QueueItemView, layout: "desktop" | "phone" = "desktop") {
  const onRemove = vi.fn();
  renderWithProviders(
    <ul>
      <QueueRow item={item} layout={layout} onRemove={onRemove} />
    </ul>,
  );
  return { onRemove, row: screen.getByRole("listitem") };
}

describe("QueueRow", () => {
  it("names a movie by its library title and an unmatched download by its release", () => {
    renderWithProviders(
      <ul>
        <QueueRow
          item={makeQueueItem({ id: "a", title: "Furiosa" })}
          layout="phone"
          onRemove={vi.fn()}
        />
        <QueueRow
          item={makeQueueItem({ id: "b", name: "Some.Release.2024" })}
          layout="phone"
          onRemove={vi.fn()}
        />
      </ul>,
    );

    expect(
      screen.getAllByRole("listitem").map((row) => row.querySelector("p")?.textContent),
    ).toEqual(["Furiosa", "Some.Release.2024"]);
  });

  it("shows a download's percent, sizes in one unit, speed and time left", () => {
    const { row } = renderRow(
      makeQueueItem({
        title: "None Shall Escape",
        artist: "Johnny Clarke",
        client: "qBittorrent",
        state: { kind: "downloading" },
        progress: 0.63,
        downloaded_bytes: 412 * MEGABYTE,
        size_bytes: 655 * MEGABYTE,
        speed_bytes_per_sec: 2.1 * MEGABYTE,
        eta_secs: 4_000,
      }),
    );

    expect(row).toHaveTextContent("63%");
    expect(row).toHaveTextContent("qBittorrent · 412 of 655 MB · 2.1 MB/s · 1 h 6 min left");
  });

  it("says a paused or queued download's state instead of a speed", () => {
    const { row } = renderRow(
      makeQueueItem({
        client: "slskd",
        state: { kind: "paused" },
        downloaded_bytes: 1.2e9,
        size_bytes: 4.7e9,
      }),
    );

    expect(row).toHaveTextContent("slskd · 1.2 of 4.7 GB · Paused");
    expect(within(row).getByRole("button", { name: "Resume Some.Release" })).toBeInTheDocument();
  });

  it("names the client's reason on a download that errored", () => {
    const { row } = renderRow(
      makeQueueItem({ state: { kind: "errored", reason: "tracker unreachable" } }),
    );

    expect(row).toHaveTextContent("tracker unreachable");
    expect(within(row).queryByRole("button", { name: /^Pause/ })).not.toBeInTheDocument();
  });

  it("pauses a download and keeps a refused pause on its row", async () => {
    const user = userEvent.setup();
    const paused: string[] = [];
    server.use(
      http.post("/api/queue/:id/pause", ({ params }) => {
        paused.push(String(params.id));
        return apiError(503, "unavailable", "qBittorrent did not answer");
      }),
    );
    const { row } = renderRow(makeQueueItem({ id: "h1", state: { kind: "downloading" } }));

    await user.click(within(row).getByRole("button", { name: "Pause Some.Release" }));

    expect(await within(row).findByRole("alert")).toHaveTextContent("qBittorrent did not answer");
    expect(paused).toEqual(["h1"]);
  });

  it("asks to remove the download it shows", async () => {
    const user = userEvent.setup();
    const { row, onRemove } = renderRow(makeQueueItem({ id: "h2", title: "Furiosa" }));

    await user.click(within(row).getByRole("button", { name: "Remove Furiosa" }));

    expect(onRemove).toHaveBeenCalledWith({ queueId: "h2", title: "Furiosa" });
  });

  it("draws no actions on the phone", () => {
    const { row } = renderRow(makeQueueItem({ state: { kind: "downloading" } }), "phone");

    expect(within(row).queryByRole("button")).not.toBeInTheDocument();
  });
});

describe("StuckGrabRow", () => {
  const DAY = 86_400;

  it("names the grab by its queue item and counts the days since its bytes last moved", () => {
    const now = Math.floor(Date.now() / 1000);
    renderWithProviders(
      <ul>
        <StuckGrabRow
          grab={makeStuckGrab({ grabbed_at: now - 9 * DAY, last_progress_at: now - 4 * DAY - 60 })}
          item={makeQueueItem({ title: "Asa Breed", artist: "Matthew Dear" })}
          layout="desktop"
          onRemove={vi.fn()}
        />
      </ul>,
    );

    expect(screen.getByRole("listitem")).toHaveTextContent(
      "Matthew Dear · Asa Breedslskd · No progress in 4 days",
    );
  });

  it("falls back to the release title once the client no longer lists it", () => {
    renderWithProviders(
      <ul>
        <StuckGrabRow
          grab={makeStuckGrab({ title: "Matthew Dear - Asa Breed", client: null })}
          item={undefined}
          layout="phone"
          onRemove={vi.fn()}
        />
      </ul>,
    );

    expect(screen.getByRole("listitem")).toHaveTextContent(/^Matthew Dear - Asa BreedNo progress/);
  });

  it("offers no Remove for a grab the client returned no handle for", () => {
    renderWithProviders(
      <ul>
        <StuckGrabRow
          grab={makeStuckGrab({ queue_id: null })}
          item={undefined}
          layout="desktop"
          onRemove={vi.fn()}
        />
      </ul>,
    );

    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});
