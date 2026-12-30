import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, ws } from "msw";
import { Route, Routes } from "react-router";

import type { SubtitleSettingsView, SubtitlesView } from "@/lib/api";
import { useQueueSocket } from "@/lib/ws";
import {
  apiError,
  makeSubtitles,
  makeSubtitleSettings,
  makeSubtitlesWorking,
  SAVED_SUBTITLES,
} from "@/test/fixtures";
import { allowedRow, serveHomeSwitch } from "@/test/home-network";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import {
  SubtitlesCard,
  SubtitlesPage,
  SubtitlesSummary,
} from "@/routes/admin/settings/subtitles/SubtitlesCard";

type Body = Record<string, unknown>;

const TESTED = {
  status: "healthy",
  detail: null,
  sentences: [
    { language: "es", text: "¿Me echaste de menos?" },
    { language: "bg", text: "Липсвах ли ти?" },
  ],
};

// Serves the settings and the counts; a save is stored and read back as the server does it.
function serve({
  settings = makeSubtitleSettings(),
  subtitles = makeSubtitles(),
  answer = () => HttpResponse.json(TESTED),
}: {
  settings?: SubtitleSettingsView;
  subtitles?: SubtitlesView;
  answer?: () => Response;
} = {}) {
  let row = settings;
  const puts: Body[] = [];
  const tests: Body[] = [];
  server.use(
    http.get("/api/subtitle-settings", () => HttpResponse.json(row)),
    http.get("/api/subtitles", () => HttpResponse.json(subtitles)),
    http.put("/api/subtitle-settings", async ({ request }) => {
      const body = (await request.json()) as Body;
      puts.push(body);
      const { api_key: key, ...rest } = body;
      row = {
        ...row,
        ...rest,
        has_api_key: key === undefined ? row.has_api_key : key !== null,
        updated_at: 1_798_625_100,
      };
      return HttpResponse.json(row);
    }),
    http.post("/api/subtitle-settings/test", async ({ request }) => {
      tests.push((await request.json()) as Body);
      return answer();
    }),
  );
  return { puts, tests };
}

const theSwitch = () => screen.findByRole("switch", { name: "Make subtitles" });

function rowOf(title: string): HTMLElement {
  return screen.getByText(title).closest("[data-slot=settings-row]") as HTMLElement;
}

async function fillIn(user: ReturnType<typeof userEvent.setup>): Promise<void> {
  await user.click(screen.getByRole("checkbox", { name: "Spanish" }));
  await user.click(screen.getByRole("checkbox", { name: "Bulgarian" }));
  await user.type(
    screen.getByRole("textbox", { name: "Address of the models" }),
    "http://192.168.1.10:8086/v1",
  );
  await user.type(screen.getByRole("textbox", { name: "Translating model" }), "translategemma-27b");
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("SubtitlesCard", () => {
  it("shows only the switch while it is off", async () => {
    stubDesktop();
    serve();
    renderWithProviders(<SubtitlesCard />);

    const toggle = await theSwitch();
    expect(toggle).not.toBeChecked();
    expect(toggle).toHaveAccessibleDescription(
      "Writes missing subtitles beside your movies and episodes. Subtitles you already have stay as they are.",
    );
    expect(screen.queryByText("Languages and models")).toBeNull();
    expect(screen.queryByText("Making subtitles")).toBeNull();
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("turning it on opens the fields with what each language lacks", async () => {
    stubDesktop();
    serve();
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);

    await user.click(await theSwitch());

    await waitFor(() =>
      expect(
        ["English", "Spanish", "German", "Bulgarian"].map((name) => {
          const tick = screen.getByRole("checkbox", { name });
          return [
            (tick as HTMLInputElement).getAttribute("aria-checked"),
            document.getElementById(tick.getAttribute("aria-describedby") ?? "")?.textContent,
          ];
        }),
      ).toEqual([
        ["false", "14 titles lack it"],
        ["false", "105 titles lack it"],
        ["false", "110 titles lack it"],
        ["false", "126 titles lack it"],
      ]),
    );
    expect(screen.queryByText(/to make\.|Nothing is missing/)).toBeNull();
    expect(screen.getByText("Unsaved changes")).toBeInTheDocument();
  });

  it("keeps the fields closed when the switch goes on over settings that are filled in", async () => {
    stubDesktop();
    serve({ settings: { ...SAVED_SUBTITLES, make_subtitles: false } });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);

    await user.click(await theSwitch());

    expect(rowOf("Languages and models")).toHaveTextContent(
      "Languages and models Spanish and Bulgarian · 192.168.1.10:8086Edit",
    );
    expect(screen.queryByRole("checkbox", { name: "Spanish" })).toBeNull();

    await user.click(screen.getByRole("button", { name: "Edit Languages and models" }));
    expect(await screen.findByText("105 titles lack it")).toBeInTheDocument();
    expect(
      screen.queryByText("Making subtitles"),
      "cider makes nothing before the switch is saved",
    ).toBeNull();
  });

  it("counts what a tick would make", async () => {
    stubDesktop();
    serve();
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);
    await user.click(await theSwitch());

    await user.click(screen.getByRole("checkbox", { name: "Bulgarian" }));
    expect(
      await screen.findByText("14 titles have no English text and are skipped.", { exact: false }),
    ).toHaveTextContent("112 subtitles to make. 14 titles have no English text and are skipped.");

    await user.type(screen.getByRole("textbox", { name: "Listening model" }), "whisper-large-v3");
    await user.click(screen.getByRole("checkbox", { name: "Spanish" }));
    expect(screen.getByText("231 subtitles to make.").parentElement).toHaveTextContent(
      "231 subtitles to make. 14 titles have no English text and are heard first.",
    );
  });

  it("asks for what is missing before it saves", async () => {
    stubDesktop();
    const { puts } = serve();
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);
    await user.click(await theSwitch());

    await user.click(screen.getByRole("button", { name: "Save" }));

    expect((await screen.findAllByRole("alert")).map((alert) => alert.textContent)).toEqual([
      "Tick at least one language.",
      "Enter the address of the models.",
      "Enter the translating model.",
    ]);
    expect(puts).toEqual([]);
  });

  it("saves the whole row and keeps a key it does not name", async () => {
    stubDesktop();
    const { puts } = serve({
      settings: { ...SAVED_SUBTITLES, languages: [], translating_model: null },
    });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await user.click(await screen.findByRole("checkbox", { name: "German" }));
    await user.click(screen.getByRole("checkbox", { name: "Spanish" }));
    await user.type(
      screen.getByRole("textbox", { name: "Translating model" }),
      " translategemma-27b ",
    );
    await user.clear(screen.getByRole("textbox", { name: "Listening model" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(screen.queryByText("Unsaved changes")).toBeNull());
    expect(puts).toEqual([
      {
        make_subtitles: true,
        languages: ["es", "de"],
        url: "http://192.168.1.10:8086/v1",
        translating_model: "translategemma-27b",
        listening_model: null,
      },
    ]);
    expect(
      screen.queryByRole("checkbox", { name: "German" }),
      "a save closes the fields",
    ).toBeNull();
    expect(rowOf("Languages and models")).toHaveTextContent("Spanish and German");
  });

  it("sends a typed key, and clears the saved one only when asked to", async () => {
    stubDesktop();
    const { puts } = serve({ settings: SAVED_SUBTITLES });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await user.type(await screen.findByLabelText("API key"), "example-key-0001");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(puts).toHaveLength(1));
    await user.click(await screen.findByRole("button", { name: "Edit Languages and models" }));
    await user.click(screen.getByRole("checkbox", { name: "Clear the models' API key" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(puts).toHaveLength(2));

    expect(puts.map((body) => body.api_key)).toEqual(["example-key-0001", null]);
  });

  it("stores a half-filled form while the switch is off", async () => {
    stubDesktop();
    const { puts } = serve({ settings: SAVED_SUBTITLES });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await user.clear(await screen.findByRole("textbox", { name: "Address of the models" }));
    await user.click(await theSwitch());
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0]).toMatchObject({ make_subtitles: false, url: null, languages: ["es", "bg"] });
  });

  it("asks to allow the home network and saves again", async () => {
    stubDesktop();
    const { puts } = serve();
    const home = serveHomeSwitch();
    server.use(
      http.put("/api/subtitle-settings", async ({ request }) => {
        const body = (await request.json()) as Body;
        return home.answer(() => {
          puts.push(body);
          return HttpResponse.json({ ...SAVED_SUBTITLES, listening_model: null });
        });
      }),
    );
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);
    await user.click(await theSwitch());
    await fillIn(user);

    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByText("Allow your home network first.")).toBeInTheDocument();
    expect(puts).toEqual([]);

    await user.click(screen.getByRole("button", { name: "Allow home network" }));
    await waitFor(() => expect(puts).toHaveLength(1));
    expect(home.puts).toEqual([allowedRow()]);
    await waitFor(() => expect(screen.queryByText("Unsaved changes")).toBeNull());
  });

  it("opens the fields to ask for the home network when the switch alone is saved", async () => {
    stubDesktop();
    serve({ settings: { ...SAVED_SUBTITLES, make_subtitles: false } });
    const home = serveHomeSwitch();
    server.use(
      http.put("/api/subtitle-settings", () =>
        home.answer(() => HttpResponse.json(SAVED_SUBTITLES)),
      ),
    );
    const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);

    await user.click(await theSwitch());
    await user.click(screen.getByRole("button", { name: "Save" }));

    const allow = await screen.findByRole("button", { name: "Allow home network" });
    expect(
      scrolled.mock.contexts.map((box) => (box as Element).contains(allow)),
      "the question is brought out from under the save bar, once",
    ).toEqual([true]);
  });

  it("shows one sentence per language after a Test", async () => {
    stubDesktop();
    const { tests } = serve({ settings: SAVED_SUBTITLES });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await user.click(await screen.findByRole("button", { name: "Test" }));

    const lead = await screen.findByText("“Did you miss me?” in each language:");
    expect(
      within(lead.parentElement as HTMLElement)
        .getAllByRole("listitem")
        .map((item) => item.textContent),
    ).toEqual(["Spanish · ¿Me echaste de menos?", "Bulgarian · Липсвах ли ти?"]);
    expect(rowOf("Languages and models")).toHaveTextContent("Connected");
    expect(tests).toEqual([
      {
        make_subtitles: true,
        languages: ["es", "bg"],
        url: "http://192.168.1.10:8086/v1",
        translating_model: "translategemma-27b",
        listening_model: "whisper-large-v3",
      },
    ]);
  });

  it("says why a Test failed, with no sentence", async () => {
    stubDesktop();
    serve({
      settings: SAVED_SUBTITLES,
      subtitles: makeSubtitlesWorking(),
      answer: () =>
        HttpResponse.json({
          status: "unhealthy",
          detail: "The server did not accept this API key.",
          sentences: [],
        }),
    });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await user.click(await screen.findByRole("button", { name: "Test" }));

    expect(await screen.findByText("The server did not accept this API key.")).toBeInTheDocument();
    expect(rowOf("Languages and models")).toHaveTextContent("Can't connect");
    expect(screen.queryByText("“Did you miss me?” in each language:")).toBeNull();
  });

  it("never asks the models on opening", async () => {
    stubDesktop();
    const { tests } = serve({ settings: SAVED_SUBTITLES });
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    await screen.findByRole("button", { name: "Test" });
    await screen.findByText("105 titles lack it");
    expect(tests).toEqual([]);
    expect(
      within(rowOf("Languages and models")).queryByText(/Connect|connect|Checking/),
      "nothing is known of the models, so there is no chip",
    ).toBeNull();
  });

  it("shows how the models last answered, with the reason of a silence", async () => {
    stubDesktop();
    serve({
      settings: SAVED_SUBTITLES,
      subtitles: makeSubtitlesWorking({
        models: {
          state: "not_answering",
          since: 1_798_625_000,
          reason: "The models did not answer in time. If they are still starting, test again.",
        },
      }),
    });
    renderWithProviders(<SubtitlesCard />);

    expect(
      await screen.findByText("43 made · 188 left · waits for the models"),
    ).toBeInTheDocument();
    expect(rowOf("Languages and models")).toHaveTextContent(
      "Can't connect The models did not answer in time. If they are still starting, test again.",
    );
  });

  it("follows the live frame", async () => {
    stubDesktop();
    serve({ settings: SAVED_SUBTITLES, subtitles: makeSubtitlesWorking() });
    const socket = ws.link(/\/ws$/);
    let send: (view: SubtitlesView) => void = () => {
      throw new Error("the page opened no socket");
    };
    server.use(
      socket.addEventListener("connection", ({ client }) => {
        send = (view) => client.send(JSON.stringify({ type: "subtitles.progress", payload: view }));
      }),
    );
    function Live() {
      useQueueSocket();
      return <SubtitlesCard />;
    }
    renderWithProviders(<Live />);

    expect(await screen.findByText("43 made · 188 left")).toBeInTheDocument();
    expect(
      screen.getByRole("progressbar", { name: "Harbor Lights S01E03, 480 of 1,085 lines" }),
    ).toHaveAttribute("aria-valuenow", "44");
    expect(screen.getByText("Bulgarian · 44%")).toBeInTheDocument();

    act(() =>
      send(
        makeSubtitlesWorking({
          made: 44,
          now: { media_type: "movies", title: "Paper Lanterns", stage: { stage: "listening" } },
        }),
      ),
    );

    expect(await screen.findByText("44 made · 188 left")).toBeInTheDocument();
    expect(screen.getByText("Paper Lanterns")).toBeInTheDocument();
    expect(screen.getByText("Listening to its sound")).toBeInTheDocument();
    expect(screen.queryByRole("progressbar")).toBeNull();
  });

  it("says when it still reads the files", async () => {
    stubDesktop();
    serve({ settings: SAVED_SUBTITLES, subtitles: makeSubtitles({ looked: 40 }) });
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    expect(await screen.findByText("Reading your files, 40 of 131 so far.")).toBeInTheDocument();
    expect(screen.queryByText(/to make\./)).toBeNull();
  });

  it("names the missing programs", async () => {
    stubDesktop();
    serve({
      settings: SAVED_SUBTITLES,
      subtitles: makeSubtitles({ tools_missing: true, looked: 0 }),
    });
    renderWithProviders(<SubtitlesCard />, ["/admin/settings/library#subtitles"]);

    expect(
      await screen.findByText(
        "cider cannot find ffmpeg and ffprobe on this machine. Subtitles wait until both are installed.",
      ),
    ).toBeInTheDocument();
    expect(screen.queryByText("Making subtitles")).toBeNull();
    expect(screen.queryByText(/lacks? it|to make\.|so far/)).toBeNull();
  });

  it("keeps the form when the counts cannot be read, with Retry", async () => {
    stubDesktop();
    serve({ settings: SAVED_SUBTITLES });
    server.use(
      http.get("/api/subtitles", () => apiError(500, "internal", "The counts could not be read."), {
        once: true,
      }),
    );
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);

    expect(await screen.findByRole("alert")).toHaveTextContent("The counts could not be read.");
    expect(await theSwitch()).toBeChecked();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText(/^0 made · 231 left/)).toBeInTheDocument();
  });

  it("puts back what was saved on Discard", async () => {
    stubDesktop();
    serve();
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesCard />);
    await user.click(await theSwitch());
    await fillIn(user);

    await user.click(screen.getByRole("button", { name: "Discard" }));

    expect(await theSwitch()).not.toBeChecked();
    expect(screen.queryByText("Languages and models")).toBeNull();
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });
});

describe("the phone's Subtitles", () => {
  it("is one row saying how far the work is, leading to its page", async () => {
    serve({ settings: SAVED_SUBTITLES, subtitles: makeSubtitlesWorking() });
    renderWithProviders(<SubtitlesSummary />);

    const row = await screen.findByRole("link", { name: /Making subtitles · 188 left/ });
    expect(row).toHaveAttribute("href", "/admin/settings/library/subtitles");
    expect(row).toHaveTextContent("Make subtitles Making subtitles · 188 left");
  });

  it("keeps the page on the phone", async () => {
    serve({
      settings: SAVED_SUBTITLES,
      answer: () =>
        HttpResponse.json({
          status: "unhealthy",
          detail: "The server has no model called “whisper-large-v3”.",
          sentences: [],
        }),
    });
    const user = userEvent.setup();
    renderWithProviders(<SubtitlesPage />, ["/admin/settings/library/subtitles"]);

    expect(await screen.findByRole("region", { name: "Languages" })).toHaveTextContent(
      "231 subtitles to make.",
    );
    const models = screen.getByRole("region", { name: "Models" });
    expect(within(models).getByText("Secret set")).toBeInTheDocument();
    await user.click(within(models).getByRole("button", { name: "Test" }));
    expect(
      await within(models).findByText("The server has no model called “whisper-large-v3”."),
    ).toBeInTheDocument();
    expect(screen.queryByText("Languages and models")).toBeNull();
  });

  it("opens Library at its group from lg", async () => {
    stubDesktop();
    serve();
    renderWithProviders(
      <Routes>
        <Route path="/admin/settings/library/subtitles" element={<SubtitlesPage />} />
        <Route path="/admin/settings/library" element={<p>Library</p>} />
      </Routes>,
      ["/admin/settings/library/subtitles"],
    );

    expect(await screen.findByText("Library")).toBeInTheDocument();
  });
});
