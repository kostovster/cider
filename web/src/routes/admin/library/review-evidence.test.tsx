import { describe, expect, it, vi } from "vitest";
import { fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { ReviewFilesView, ReviewItemView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";
import { apiError, makeReviewCandidate, makeReviewItem } from "@/test/fixtures";
import { makeScanReviewMockup } from "@/test/mockups/scan-review";
import {
  CandidateList,
  FileList,
  FolderSummary,
  RefusalPanel,
} from "@/routes/admin/library/review-evidence";

const NOW = Date.parse("2026-11-13T18:00:00");
const COVER =
  "https://coverartarchive.org/release-group/3a5d1d6f-0bd2-4b8d-9b0b-1d1b4c1e2f3a/front-500";
const MOCKUP = makeScanReviewMockup(NOW);

function mockupItem(id: number): ReviewItemView {
  const item = MOCKUP.page.items.find((row) => row.id === id);
  if (!item) throw new Error(`no mockup row ${id}`);
  return item;
}

function coverCandidate() {
  return makeReviewCandidate({
    id: "mbid:farina:mj1",
    title: "Mushroom Jazz",
    artist: "Mark Farina",
    poster_url: COVER,
    release_type: "Album",
  });
}

function serveFiles(id: number, answer: ReviewFilesView | (() => Response)) {
  server.use(
    http.get(`/api/library/scan/review/${id}/files`, () =>
      typeof answer === "function" ? answer() : HttpResponse.json(answer),
    ),
  );
}

function mockupFiles(id: number): ReviewFilesView {
  const files = MOCKUP.files.get(id);
  if (!files) throw new Error(`no mockup files ${id}`);
  return files;
}

describe("FolderSummary", () => {
  it("shows the folder's artist, name, file count, size, format and path", () => {
    renderWithProviders(<FolderSummary item={mockupItem(101)} layout="desktop" />);

    expect(screen.getByText("Mark Farina")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Mushroom Jazz (1996)" })).toBeVisible();
    expect(screen.getByText("12 files · 334 MB · M4A")).toBeInTheDocument();
    expect(screen.getByText("/music/Mark Farina/Mushroom Jazz (1996)")).toBeInTheDocument();
  });

  it("makes the folder the phone page's heading and says a gone folder holds no file", () => {
    const gone = makeReviewItem({ folder: { file_count: 0, size_bytes: 0, formats: [] } });
    renderWithProviders(<FolderSummary item={gone} layout="phone" />);

    expect(screen.getByRole("heading", { level: 1 })).toBeVisible();
    expect(screen.getByText("0 files")).toBeInTheDocument();
  });
});

describe("FileList", () => {
  it("lists each file with its size and the tags read", async () => {
    serveFiles(213, mockupFiles(213));
    renderWithProviders(<FileList item={mockupItem(213)} layout="phone" />);

    const list = await screen.findByRole("list", { name: "Files" });
    expect(
      within(list).getByText("Electro Deluxe - Devil (20Syl Remix) [Bonus Track].mp3"),
    ).toBeInTheDocument();
    expect(within(list).getByText("9.5 MB")).toBeInTheDocument();
    expect(within(list).getByText("Tags: Home · 20syl · disc 2, track 2")).toBeInTheDocument();
  });

  it("gives each refused file its cause's short line on desktop", async () => {
    serveFiles(101, mockupFiles(101));
    renderWithProviders(<FileList item={mockupItem(101)} layout="desktop" />);

    const list = await screen.findByRole("list", { name: "Files" });
    expect(
      within(list).getAllByText("The title disagrees with the track at this disc and number"),
    ).toHaveLength(11);
    expect(
      within(list).getAllByText("The album has no track at this disc and number"),
    ).toHaveLength(1);
    expect(within(list).queryByText(/^Tags:/)).toBeNull();
  });

  it("groups the phone's refused files under each cause, stated once with its count", async () => {
    serveFiles(101, mockupFiles(101));
    renderWithProviders(<FileList item={mockupItem(101)} layout="phone" />);

    const list = await screen.findByRole("list", { name: "Files" });
    const disagrees = within(list).getByText(
      "The title disagrees with the track at this disc and number",
    );
    expect(disagrees.parentElement).toHaveTextContent("11");
    const noTrack = within(list).getByText("The album has no track at this disc and number");
    expect(noTrack.parentElement).toHaveTextContent("1");
    expect(within(list).getAllByText(/\.m4a$/)).toHaveLength(12);
    expect(within(list).queryByText(/^Tags:/)).toBeNull();
  });

  it("groups the phone's files by their cause, whatever detail each refusal gave", async () => {
    const heldTrack = (name: string) => ({
      name,
      size_bytes: 9_000_000,
      format: "FLAC",
      tags: null,
      refusal: "held_track" as const,
    });
    serveFiles(213, {
      files: [heldTrack("03 - Home.flac"), heldTrack("04 - Devil.flac")],
      more: 0,
    });
    renderWithProviders(<FileList item={mockupItem(213)} layout="phone" />);

    const list = await screen.findByRole("list", { name: "Files" });
    const held = within(list).getAllByText("Its track already holds a file");
    expect(held).toHaveLength(1);
    expect(held[0]?.parentElement).toHaveTextContent("2");
  });

  it("counts the files past the listed ones", async () => {
    serveFiles(213, { ...mockupFiles(213), more: 12 });
    renderWithProviders(<FileList item={mockupItem(213)} layout="desktop" />);

    expect(await screen.findByText("12 more files")).toBeInTheDocument();
  });

  it("shows a failed read where the files go, with a Retry that reads again", async () => {
    let calls = 0;
    serveFiles(213, () => {
      calls += 1;
      return calls === 1
        ? apiError(503, "unavailable", "The library scan is not configured.")
        : HttpResponse.json(mockupFiles(213));
    });
    const user = userEvent.setup();
    renderWithProviders(<FileList item={mockupItem(213)} layout="desktop" />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The library scan is not configured.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("list", { name: "Files" })).toBeInTheDocument();
  });
});

describe("CandidateList", () => {
  it("rows each candidate with its artist, year, type, why and score, the refused one marked", () => {
    renderWithProviders(
      <CandidateList
        item={mockupItem(101)}
        layout="desktop"
        selectedId="mbid:farina:mj1"
        refusedId="mbid:farina:mj1"
        onSelect={() => undefined}
        footer={null}
      />,
    );

    const [refused, other] = screen.getAllByRole("radio");
    expect(refused).toBeChecked();
    expect(refused).toHaveTextContent("Mushroom Jazz");
    expect(refused).toHaveTextContent("Refused");
    expect(refused).toHaveTextContent("Mark Farina · 1996 · Album");
    expect(refused).toHaveTextContent("Artist, title and year match the folder");
    expect(refused).toHaveTextContent("92%match");
    expect(other).not.toBeChecked();
    expect(other).not.toHaveTextContent("Refused");
    expect(other).toHaveTextContent("Artist matches, title and year differ");
    expect(other).toHaveTextContent("41%");
  });

  it("drops the artist and the why line on the phone", () => {
    renderWithProviders(
      <CandidateList
        item={mockupItem(213)}
        layout="phone"
        selectedId="mbid:213:rg"
        refusedId={null}
        onSelect={() => undefined}
        footer={null}
      />,
    );

    const radio = screen.getByRole("radio");
    expect(radio).toHaveTextContent("2013 · Album");
    expect(radio).not.toHaveTextContent("Electro Deluxe");
    expect(radio).not.toHaveTextContent("match the folder");
  });

  it("picks another candidate", async () => {
    const onSelect = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <CandidateList
        item={mockupItem(101)}
        layout="desktop"
        selectedId="mbid:farina:mj1"
        refusedId={null}
        onSelect={onSelect}
        footer={null}
      />,
    );

    await user.click(screen.getByRole("radio", { name: /Mushroom Jazz 2/ }));
    expect(onSelect).toHaveBeenCalledWith("mbid:farina:mj2");
  });

  it("shows a stored candidate's poster through the artwork proxy, leaving out facts it lacks", () => {
    const movie = makeReviewItem({
      candidates: [makeReviewCandidate({ poster_url: "https://img.test/matrix.jpg", why: null })],
    });
    const { container } = renderWithProviders(
      <CandidateList
        item={movie}
        layout="desktop"
        selectedId="tmdb:603"
        refusedId={null}
        onSelect={() => undefined}
        footer={null}
      />,
    );

    expect(container.querySelector("img")).toHaveAttribute(
      "src",
      "/api/artwork?url=https%3A%2F%2Fimg.test%2Fmatrix.jpg",
    );
    expect(screen.getByRole("radio")).toHaveTextContent("The Matrix1999");
  });

  it("shows a music candidate's cover through the artwork proxy", () => {
    const album = makeReviewItem({ media_type: "music", candidates: [coverCandidate()] });
    const { container } = renderWithProviders(
      <CandidateList
        item={album}
        layout="desktop"
        selectedId={null}
        refusedId={null}
        onSelect={() => undefined}
        footer={null}
      />,
    );

    expect(container.querySelector("img")).toHaveAttribute(
      "src",
      `/api/artwork?url=${encodeURIComponent(COVER)}`,
    );
  });

  it("falls back to the disc tile when a cover fails to load", () => {
    const album = makeReviewItem({ media_type: "music", candidates: [coverCandidate()] });
    const { container } = renderWithProviders(
      <CandidateList
        item={album}
        layout="desktop"
        selectedId={null}
        refusedId={null}
        onSelect={() => undefined}
        footer={null}
      />,
    );

    const cover = container.querySelector("img");
    if (cover === null) throw new Error("no cover image");
    fireEvent.error(cover);

    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("svg.lucide-disc3")).not.toBeNull();
  });

  it("says nothing scored high enough for a row with no candidate", () => {
    renderWithProviders(
      <CandidateList
        item={makeReviewItem({ candidates: [] })}
        layout="desktop"
        selectedId={null}
        refusedId={null}
        onSelect={() => undefined}
        footer={null}
      />,
    );

    expect(screen.queryByRole("radio")).toBeNull();
    expect(screen.getByText(/Nothing the search returned scored high enough/)).toBeInTheDocument();
  });
});

describe("RefusalPanel", () => {
  const refusal = {
    kind: "adopt" as const,
    summary:
      "No file fits Mushroom Jazz: 11 titles disagree with their track, 1 file has no track at " +
      "its number.",
    refusedAt: Math.floor(new Date().setHours(9, 14, 0, 0) / 1000),
  };

  it("heads a refusal with its time, states it, and offers Search another title", async () => {
    const onSearch = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(<RefusalPanel refusal={refusal} layout="desktop" onSearch={onSearch} />);

    const panel = screen.getByRole("region", { name: "Adopt refused" });
    expect(panel).toHaveTextContent("Today 09:14");
    expect(panel).toHaveTextContent(refusal.summary);
    await user.click(within(panel).getByRole("button", { name: "Search another title" }));
    expect(onSearch).toHaveBeenCalledOnce();
  });

  it("keeps a refusal's heading, time and sentence at AA on the failed tint", () => {
    renderWithProviders(<RefusalPanel refusal={refusal} layout="desktop" onSearch={null} />);

    const panel = screen.getByRole("region", { name: "Adopt refused" });
    for (const element of [
      within(panel).getByText("Adopt refused").parentElement,
      panel.querySelector("time"),
      panel.querySelector("p"),
    ]) {
      expectText("refusal panel", classesOf(element), surfaceOf(element));
    }
  });

  it("keeps a still-running decision's heading and sentence at AA", () => {
    renderWithProviders(
      <RefusalPanel
        refusal={{ kind: "running", summary: "It may still finish.", refusedAt: null }}
        layout="desktop"
        onSearch={null}
      />,
    );

    const panel = screen.getByRole("region", { name: "Still running" });
    for (const element of [
      within(panel).getByText("Still running").parentElement,
      panel.querySelector("p"),
    ]) {
      expectText("still-running panel", classesOf(element), surfaceOf(element));
    }
  });

  it("shows a decision the router's limit cut off as still running, with no way on", () => {
    renderWithProviders(
      <RefusalPanel
        refusal={{ kind: "running", summary: "It may still finish.", refusedAt: null }}
        layout="phone"
        onSearch={null}
      />,
    );

    const panel = screen.getByRole("region", { name: "Still running" });
    expect(panel).toHaveTextContent("It may still finish.");
    expect(within(panel).queryByRole("button")).toBeNull();
    expect(panel.querySelector("time")).toBeNull();
  });
});
