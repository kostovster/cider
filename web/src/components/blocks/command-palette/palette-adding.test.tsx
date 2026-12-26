import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { MOVIES_FOLDER, SEVERANCE, stubLists } from "@/test/add-title";
import { holdClosing } from "@/test/closing";
import {
  expectAt,
  field,
  movieCandidate,
  renderOpenPalette,
  resetPalette,
  selectedRow,
  stubTmdb,
} from "@/test/command-palette";
import { apiError } from "@/test/fixtures";
import { server } from "@/test/server";
import { useUiStore } from "@/store";
import type { AddPick } from "@/store/add-title";

const SILO = movieCandidate();

beforeEach(resetPalette);

function stubAdd(answered: Promise<void> = Promise.resolve()) {
  const sent: unknown[] = [];
  server.use(
    http.post("/api/movies", async ({ request }) => {
      sent.push(await request.json());
      await answered;
      return HttpResponse.json({ id: 42, title: "Silo", release_gate: null }, { status: 201 });
    }),
  );
  return sent;
}

async function askTmdbByKey(typed: string) {
  const user = userEvent.setup();
  const { onClose } = renderOpenPalette();
  await user.type(field(), typed);
  await waitFor(() => expect(selectedRow()).toHaveTextContent("Search TMDB"));
  await user.keyboard("{Enter}");
  await screen.findByRole("group", { name: /^TMDB.*results?$/ });
  return { user, onClose };
}

describe("CommandPalette, a row that adds", () => {
  it("adds a movie with nothing to ask in two Enters, and opens its page", async () => {
    stubLists();
    stubTmdb([SILO]);
    const sent = stubAdd();

    const { user, onClose } = await askTmdbByKey("silo");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("SiloMovie · 2020Add"));
    await user.keyboard("{Enter}");

    await expectAt("/admin/movies/42");
    expect(onClose).toHaveBeenCalled();
    expect(await screen.findByText("Added “Silo”, searching now")).toBeInTheDocument();
    expect(sent).toEqual([
      { tmdb_id: 1, root_folder_id: 1, quality_profile_id: 1, monitored: true },
    ]);
  });

  it("sends one add for Enter pressed again and a tap while it runs", async () => {
    stubLists();
    stubTmdb([SILO]);
    let release: () => void = () => {};
    const sent = stubAdd(
      new Promise<void>((resolve) => {
        release = resolve;
      }),
    );

    const { user } = await askTmdbByKey("silo");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Silo"));
    await user.keyboard("{Enter}{Enter}");
    const row = await screen.findByRole("option", { name: /Silo.*Adding…/ });
    await user.dblClick(row);
    release();

    await expectAt("/admin/movies/42");
    expect(sent).toHaveLength(1);
  });

  it("shows a refusal under its row and stays open", async () => {
    stubLists();
    stubTmdb([SILO]);
    server.use(http.post("/api/movies", () => apiError(502, "upstream", "TMDB did not answer.")));

    const { user, onClose } = await askTmdbByKey("silo");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Silo"));
    await user.keyboard("{Enter}");

    const group = screen.getByRole("group", { name: /^TMDB/ });
    expect(await within(group).findByRole("alert")).toHaveTextContent("TMDB did not answer.");
    expect(onClose).not.toHaveBeenCalled();
  });

  it.each<[string, AddPick, Parameters<typeof stubLists>[0]]>([
    ["a series, for its seasons", { kind: "series", candidate: SEVERANCE }, {}],
    [
      "a movie with two folders",
      { kind: "movie", candidate: SILO },
      { folders: [MOVIES_FOLDER, { ...MOVIES_FOLDER, id: 8 }] },
    ],
  ])("opens the dialog when there is a question: %s", async (_case, pick, lists) => {
    stubLists(lists);
    stubTmdb(
      pick.kind === "movie" ? [pick.candidate] : [],
      pick.kind === "series" ? [pick.candidate] : [],
    );

    const { user, onClose } = await askTmdbByKey("silo");
    await user.click(screen.getByRole("option", { name: /Add$/ }));

    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(useUiStore.getState().addTitleModal).toEqual({ step: "add", pick });
    expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/movies$/);
  });
});

describe("CommandPalette closing while an add runs", () => {
  async function endAddAsItCloses(stub: (answered: Promise<void>) => void) {
    stubLists();
    stubTmdb([SILO]);
    let release: () => void = () => {};
    stub(
      new Promise<void>((resolve) => {
        release = resolve;
      }),
    );
    holdClosing();
    const { user } = await askTmdbByKey("silo");
    const palette = screen.getByRole("dialog", { name: "Command palette" });
    await user.click(screen.getByRole("option", { name: /Add$/ }));
    await screen.findByRole("option", { name: /Adding…$/ });

    await user.keyboard("{Escape}");
    expect(palette).toHaveAttribute("data-state", "closed");
    release();
    return palette;
  }

  it("opens no page, and says in a notice that the title was added", async () => {
    await endAddAsItCloses(stubAdd);

    expect(await screen.findByText("Added “Silo”, searching now")).toBeInTheDocument();
    expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/movies$/);
  });

  it("says a refusal in a notice", async () => {
    await endAddAsItCloses((answered) =>
      server.use(
        http.post("/api/movies", async () => {
          await answered;
          return apiError(502, "upstream", "TMDB did not answer.");
        }),
      ),
    );

    await waitFor(() =>
      expect(document.querySelector("[data-sonner-toast]")).toHaveTextContent(
        "TMDB did not answer.",
      ),
    );
  });

  it("asks nothing", async () => {
    const palette = await endAddAsItCloses((answered) =>
      server.use(
        http.get("/api/root-folders", async () => {
          await answered;
          return HttpResponse.json([MOVIES_FOLDER, { ...MOVIES_FOLDER, id: 8 }]);
        }),
      ),
    );

    expect(await within(palette).findByText("Add")).toBeInTheDocument();
    expect(useUiStore.getState().addTitleModal).toBeNull();
  });
});
