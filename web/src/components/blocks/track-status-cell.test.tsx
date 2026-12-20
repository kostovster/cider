import { describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import type { PathParams } from "msw";
import { QueryClient } from "@tanstack/react-query";

import { TrackStatusCell } from "@/components/blocks/track-status-cell";
import { Table, TableBody, TableCell, TableRow } from "@/components/ui/table";
import type { SetTrackMonitoredRequest } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { apiError, makeTrackView } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { classesOf, expectText, HOVER } from "@/test/contrast";
import { server } from "@/test/server";

const TOGGLE = "Toggle monitoring for track 3";

function capturePatch(): { body: SetTrackMonitoredRequest | null } {
  const captured: { body: SetTrackMonitoredRequest | null } = { body: null };
  server.use(
    http.patch<PathParams, SetTrackMonitoredRequest>(
      "/api/artists/1/albums/2/tracks/7",
      async ({ request }) => {
        captured.body = await request.json();
        return new HttpResponse(null, { status: 204 });
      },
    ),
  );
  return captured;
}

describe("TrackStatusCell", () => {
  it("renders a standard-edition track's state with no toggle", () => {
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({ id: 7, number: 3, has_file: false, state: "missing" })}
      />,
    );

    expect(screen.getByText("Missing")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: TOGGLE })).not.toBeInTheDocument();
  });

  it("reads a file-less optional track as optional and wants it again on toggle", async () => {
    const user = userEvent.setup();
    const captured = capturePatch();
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "optional",
          edition_extra: "optional",
        })}
      />,
    );

    expect(screen.getByText("Optional (not on the standard edition)")).toBeInTheDocument();
    expect(screen.queryByText("Missing")).not.toBeInTheDocument();
    const toggle = screen.getByRole("button", { name: TOGGLE });
    expect(toggle).toHaveAttribute("aria-pressed", "false");

    await user.click(toggle);

    await waitFor(() => expect(captured.body).toEqual({ monitored: true }));
  });

  it("says since when an optional track has been optional", () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 9, 2, 12, 0));
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={new Date(2026, 8, 30, 9).toISOString()}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "optional",
          edition_extra: "optional",
        })}
      />,
    );

    expect(
      screen.getByText("Optional (not on the standard edition) since 30 Sep"),
    ).toBeInTheDocument();
  });

  it("renders a re-wanted track's state and makes it optional again on toggle", async () => {
    const user = userEvent.setup();
    const captured = capturePatch();
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "missing",
          edition_extra: "wanted",
        })}
      />,
    );

    expect(screen.getByText("Missing")).toBeInTheDocument();
    const toggle = screen.getByRole("button", { name: TOGGLE });
    expect(toggle).toHaveAttribute("aria-pressed", "true");

    await user.click(toggle);

    await waitFor(() => expect(captured.body).toEqual({ monitored: false }));
  });

  it("refreshes the album and artist lists and Home once the toggle lands", async () => {
    const user = userEvent.setup();
    capturePatch();
    const queryClient = new QueryClient();
    queryClient.setQueryData(queryKeys.albums({}), []);
    queryClient.setQueryData(queryKeys.artists({}), []);
    queryClient.setQueryData(queryKeys.home(), {});
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "optional",
          edition_extra: "optional",
        })}
      />,
      ["/"],
      { queryClient },
    );

    await user.click(screen.getByRole("button", { name: TOGGLE }));

    await waitFor(() => {
      expect(queryClient.getQueryState(queryKeys.albums({}))?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(queryKeys.artists({}))?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(queryKeys.home())?.isInvalidated).toBe(true);
    });
  });

  it("says under the cell, with no toast, when the toggle fails", async () => {
    const user = userEvent.setup();
    server.use(
      http.patch("/api/artists/1/albums/2/tracks/7", () =>
        apiError(404, "not_found", "Track not found"),
      ),
    );
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "optional",
          edition_extra: "optional",
        })}
      />,
    );

    await user.click(screen.getByRole("button", { name: TOGGLE }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Track not found");
  });

  it("renders the served state, not one derived from the edition mark", () => {
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: false,
          state: "missing",
          edition_extra: "optional",
        })}
      />,
    );

    expect(screen.getByText("Missing")).toBeInTheDocument();
    expect(screen.queryByText("Optional (not on the standard edition)")).not.toBeInTheDocument();
  });

  it("renders an optional track that has a file by its state", () => {
    renderWithProviders(
      <TrackStatusCell
        artistId={1}
        albumId={2}
        editionJudgedAt={null}
        track={makeTrackView({
          id: 7,
          number: 3,
          has_file: true,
          state: "available",
          edition_extra: "optional",
        })}
      />,
    );

    expect(screen.getByText("Available")).toBeInTheDocument();
    expect(screen.queryByText("Optional (not on the standard edition)")).not.toBeInTheDocument();
  });
});

describe("TrackStatusCell palette A contrast", () => {
  it.each([
    ["optional", "Optional (not on the standard edition)"],
    ["missing", "Missing"],
    ["available", "Available"],
  ] as const)("keeps the %s status at AA on the card and on a hovered row", (state, text) => {
    renderWithProviders(
      <Table>
        <TableBody>
          <TableRow>
            <TableCell>
              <TrackStatusCell
                artistId={1}
                albumId={2}
                editionJudgedAt={null}
                track={makeTrackView({ id: 7, number: 3, state, edition_extra: null })}
              />
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>,
    );
    const status = classesOf(screen.getByText(text));
    const row = classesOf(screen.getByRole("row"));
    expectText(`${state} on the card`, status, ["--card"]);
    expectText(`${state} on a hovered row`, status, [row, "--card"], { variants: HOVER });
  });
});
