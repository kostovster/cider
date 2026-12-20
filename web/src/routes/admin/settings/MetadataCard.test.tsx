import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { MetadataSettingsView } from "@/lib/api";
import { RestartWaitProvider } from "@/components/blocks/restart-banner";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { renderRestartingCard } from "@/test/restarting-card";
import { MetadataCard, type MetadataCardProps } from "@/routes/admin/settings/MetadataCard";
import { apiError } from "@/test/fixtures";

const SETTINGS: MetadataSettingsView = {
  has_tmdb_api_key: true,
  musicbrainz_user_agent: "cider/1.0 ( ops@example.com )",
  tmdb_region: "US",
  updated_at: 1700000000,
};

type Body = Record<string, unknown>;

function stubGet(settings: MetadataSettingsView = SETTINGS): { probes: Body[] } {
  const probes: Body[] = [];
  server.use(
    http.get("/api/metadata-settings", () => HttpResponse.json(settings)),
    http.post("/api/metadata-settings/test", async ({ request }) => {
      probes.push((await request.json()) as Body);
      return HttpResponse.json({ status: "healthy" });
    }),
  );
  return { probes };
}

function capturePut(): { body: () => Body | null } {
  let body: Body | null = null;
  server.use(
    http.put("/api/metadata-settings", async ({ request }) => {
      body = (await request.json()) as Body;
      return HttpResponse.json(SETTINGS);
    }),
  );
  return { body: () => body };
}

function renderCard(props: MetadataCardProps = {}) {
  return renderRestartingCard(<MetadataCard {...props} />);
}

async function openSource(user: UserEvent, name: "TMDB" | "MusicBrainz"): Promise<void> {
  await user.click(await screen.findByRole("button", { name: new RegExp(`^${name}`) }));
}

async function chooseRegion(user: UserEvent, name: string): Promise<void> {
  if (screen.queryByRole("combobox", { name: "Region" }) === null) {
    await openSource(user, "TMDB");
  }
  await user.click(await screen.findByRole("combobox", { name: "Region" }));
  // A role-and-name query computes the accessible name of every country option,
  // here and in Radix's hidden native select: ~300 ms of CPU per pick, enough to
  // push a test past its 5 s budget on a loaded host. Text within the open
  // listbox finds the same item in a few ms.
  await user.click(within(await screen.findByRole("listbox")).getByText(name));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

async function contactField(user: UserEvent): Promise<HTMLElement> {
  await openSource(user, "MusicBrainz");
  return screen.getByLabelText("Contact email");
}

async function tmdbKey(user: UserEvent): Promise<HTMLElement> {
  await openSource(user, "TMDB");
  return screen.getByLabelText("TMDB API key");
}

async function restartWaitEnds(): Promise<void> {
  await screen.findByText("cider is back");
}

const SAVE = "Save and restart";

function serveRestartingSave(): { probes: Body[] } {
  let stored: MetadataSettingsView = { ...SETTINGS };
  const probes: Body[] = [];
  server.use(
    http.get("/api/metadata-settings", () => HttpResponse.json(stored)),
    http.post("/api/metadata-settings/test", async ({ request }) => {
      probes.push((await request.json()) as Body);
      return HttpResponse.json({ status: "healthy" });
    }),
    http.put("/api/metadata-settings", async ({ request }) => {
      const body = (await request.json()) as Pick<
        MetadataSettingsView,
        "tmdb_region" | "musicbrainz_user_agent"
      >;
      stored = {
        ...stored,
        tmdb_region: body.tmdb_region,
        musicbrainz_user_agent: body.musicbrainz_user_agent ?? null,
      };
      return HttpResponse.json(stored);
    }),
  );
  return { probes };
}

// A probe of one source alone leaves the other out with a null.
function lastProbe(probes: readonly Body[], source: "tmdb" | "musicbrainz"): Body | undefined {
  const other = source === "tmdb" ? "musicbrainz_user_agent" : "tmdb_api_key";
  return probes.filter((probe) => probe[other] === null).at(-1);
}

describe("MetadataCard", () => {
  it("reads both sources Healthy from a probe of each alone, with TMDB's key and region from lg", async () => {
    stubDesktop();
    const calls = stubGet();
    renderCard();

    expect(await screen.findAllByText("Healthy")).toHaveLength(2);
    expect(
      screen.getByText("Movies and series · key saved · region United States"),
    ).toBeInTheDocument();
    expect(screen.getByText("Music")).toBeInTheDocument();
    expect(calls.probes).toEqual(
      expect.arrayContaining([
        { tmdb_region: "US", musicbrainz_user_agent: null },
        {
          tmdb_region: "US",
          musicbrainz_user_agent: "cider/1.0 ( ops@example.com )",
          tmdb_api_key: null,
        },
      ]),
    );
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("reads a source with nothing saved Not set up, and probes only the other", async () => {
    const calls = stubGet({ ...SETTINGS, has_tmdb_api_key: false });
    renderCard();

    expect(await screen.findByText("Not set up")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^TMDB/ })).toHaveTextContent(
      "Not set up · Movies and series",
    );
    await screen.findByText("Healthy");
    expect(calls.probes).toHaveLength(1);
  });

  it("puts a failing source's reason under its row", async () => {
    stubGet();
    server.use(
      http.post("/api/metadata-settings/test", () =>
        HttpResponse.json({ status: "unhealthy", detail: "TMDB did not accept this API key" }),
      ),
    );
    renderCard();

    expect(await screen.findAllByText("Failing")).toHaveLength(2);
    expect(screen.getAllByText("TMDB did not accept this API key")).toHaveLength(2);
  });

  it("opens a source's fields from its row and saves the whole row through Save and restart", async () => {
    stubGet();
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    expect(screen.queryByRole("button", { name: SAVE })).toBeNull();
    await chooseRegion(user, "United Kingdom");
    expect(screen.getByLabelText("TMDB API key")).toHaveAttribute(
      "placeholder",
      "Leave blank to keep current",
    );
    await user.click(screen.getByRole("button", { name: SAVE }));

    await restartWaitEnds();
    expect(put.body()).toEqual({
      tmdb_region: "GB",
      musicbrainz_user_agent: "cider/1.0 ( ops@example.com )",
    });
  });

  it("reads the TMDB region just saved after a restart, not an earlier Test", async () => {
    const user = userEvent.setup();
    const calls = serveRestartingSave();
    server.use(
      http.post("/api/metadata-settings/test", async ({ request }) => {
        const body = (await request.json()) as Body;
        calls.probes.push(body);
        return HttpResponse.json(
          body.musicbrainz_user_agent === null && body.tmdb_region === "FR"
            ? { status: "unhealthy", detail: "TMDB has no releases for France" }
            : { status: "healthy" },
        );
      }),
    );
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));

    await openSource(user, "TMDB");
    await user.click(screen.getByRole("button", { name: "Test TMDB" }));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Test TMDB" })).toHaveTextContent(/^Test$/),
    );
    await chooseRegion(user, "France");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await restartWaitEnds();

    expect(await screen.findByText("Failing")).toBeInTheDocument();
  });

  it("drops an earlier TMDB Test's verdict after a save that replaces only the key", async () => {
    const user = userEvent.setup();
    const calls = serveRestartingSave();
    server.use(
      http.post("/api/metadata-settings/test", async ({ request }) => {
        const body = (await request.json()) as Body;
        calls.probes.push(body);
        return HttpResponse.json(
          body.tmdb_api_key === "bad-key"
            ? { status: "unhealthy", detail: "TMDB did not accept this API key" }
            : { status: "healthy" },
        );
      }),
    );
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));

    const key = await tmdbKey(user);
    await user.type(key, "bad-key");
    await user.click(screen.getByRole("button", { name: "Test TMDB" }));
    await screen.findAllByText("Failing");
    await user.clear(key);
    await user.type(key, "good-key");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await restartWaitEnds();

    await waitFor(() => expect(screen.queryByText("Failing")).toBeNull());
    expect(screen.getAllByText("Healthy")).toHaveLength(2);
    expect(lastProbe(calls.probes, "tmdb")).toEqual({
      tmdb_region: "US",
      musicbrainz_user_agent: null,
    });
  });

  it("drops a MusicBrainz Test's verdict on Discard, back to the saved contact's", async () => {
    const user = userEvent.setup();
    const calls = stubGet();
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));
    server.use(
      http.post("/api/metadata-settings/test", () =>
        HttpResponse.json({ status: "unhealthy", detail: "MusicBrainz refused this contact" }),
      ),
    );

    await user.type(await contactField(user), "x");
    await user.click(screen.getByRole("button", { name: "Test MusicBrainz" }));
    await screen.findAllByText("Failing");
    await user.click(screen.getByRole("button", { name: "Discard" }));

    await waitFor(() => expect(screen.queryByText("Failing")).toBeNull());
    // Both rows' chips, and the verdict beside Test in MusicBrainz's open pane.
    expect(screen.getAllByText("Healthy")).toHaveLength(3);
  });

  it("probes the TMDB region just saved once cider is back", async () => {
    const user = userEvent.setup();
    const calls = serveRestartingSave();
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));

    await chooseRegion(user, "France");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await restartWaitEnds();

    await waitFor(() =>
      expect(lastProbe(calls.probes, "tmdb")).toMatchObject({ tmdb_region: "FR" }),
    );
  });

  it("probes the MusicBrainz contact just saved once cider is back", async () => {
    const user = userEvent.setup();
    const calls = serveRestartingSave();
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));

    const contact = await contactField(user);
    await user.clear(contact);
    await user.type(contact, "new@example.com");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await restartWaitEnds();

    await waitFor(() =>
      expect(lastProbe(calls.probes, "musicbrainz")).toMatchObject({
        musicbrainz_user_agent: "cider/1.0 ( new@example.com )",
      }),
    );
  });

  it("echoes the User-Agent read just before the save when the contact is untouched", async () => {
    let gets = 0;
    stubGet();
    server.use(
      http.get("/api/metadata-settings", () => {
        gets += 1;
        return HttpResponse.json(
          gets === 1
            ? SETTINGS
            : { ...SETTINGS, musicbrainz_user_agent: "cider/2.0 ( ops@example.com )" },
        );
      }),
    );
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await chooseRegion(user, "Germany");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({
      tmdb_region: "DE",
      musicbrainz_user_agent: "cider/2.0 ( ops@example.com )",
    });
    await restartWaitEnds();
  });

  it("echoes a contact another writer changed while this one stayed untouched", async () => {
    let gets = 0;
    stubGet();
    server.use(
      http.get("/api/metadata-settings", () => {
        gets += 1;
        return HttpResponse.json(
          gets === 1
            ? SETTINGS
            : { ...SETTINGS, musicbrainz_user_agent: "cider/1.0 ( other@example.com )" },
        );
      }),
    );
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await chooseRegion(user, "Germany");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({
      tmdb_region: "DE",
      musicbrainz_user_agent: "cider/1.0 ( other@example.com )",
    });
    await restartWaitEnds();
  });

  it("replaces only the contact, keeping the stored app name and version", async () => {
    stubGet({ ...SETTINGS, musicbrainz_user_agent: "myapp/2.3 ( old@example.com )" });
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    const contact = await contactField(user);
    await user.clear(contact);
    await user.type(contact, "  me@example.org ");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({
      tmdb_region: "US",
      musicbrainz_user_agent: "myapp/2.3 ( me@example.org )",
    });
    await restartWaitEnds();
  });

  it("wraps a contact in a cider User-Agent when none is stored", async () => {
    stubGet({ ...SETTINGS, musicbrainz_user_agent: null });
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await user.type(await contactField(user), "me@example.org");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({
      tmdb_region: "US",
      musicbrainz_user_agent: "cider ( me@example.org )",
    });
    await restartWaitEnds();
  });

  it("reads the contact from the last parentheses of the User-Agent", async () => {
    stubGet({
      ...SETTINGS,
      musicbrainz_user_agent: "myapp/2.3 (+https://example.com) ( ops@example.com )",
    });
    const user = userEvent.setup();
    renderCard();

    expect(await contactField(user)).toHaveValue("ops@example.com");
  });

  it("loads a long User-Agent with an unclosed parenthesis without stalling", async () => {
    const userAgent = `(${" ".repeat(4000)}`;
    stubGet({ ...SETTINGS, musicbrainz_user_agent: userAgent });
    const user = userEvent.setup();
    renderCard();

    expect(await contactField(user)).toHaveValue("(");
  });

  it("sends a null User-Agent when the contact is cleared", async () => {
    stubGet();
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await user.clear(await contactField(user));
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({ tmdb_region: "US", musicbrainz_user_agent: null });
    await restartWaitEnds();
  });

  it("refuses a contact with parentheses, which the saved User-Agent could not be read back from", async () => {
    stubGet();
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    const contact = await contactField(user);
    await user.clear(contact);
    await user.type(contact, "me (at) example.org");
    await user.click(screen.getByRole("button", { name: SAVE }));

    expect(
      await screen.findByText("Enter only the contact, without parentheses."),
    ).toBeInTheDocument();
    expect(put.body()).toBeNull();
  });

  it("refuses a whole User-Agent typed over a stored one that has no contact", async () => {
    stubGet({ ...SETTINGS, musicbrainz_user_agent: "cider/1.0" });
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await user.type(await contactField(user), " ( me@example.org )");
    await user.click(screen.getByRole("button", { name: SAVE }));

    expect(
      await screen.findByText("Enter only the contact, without parentheses."),
    ).toBeInTheDocument();
    expect(put.body()).toBeNull();
  });

  it("asks before closing a source whose edit is unsaved", async () => {
    stubGet();
    const user = userEvent.setup();
    renderCard();

    await user.type(await contactField(user), " (x)");
    await openSource(user, "MusicBrainz");

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
  });

  it("saves other fields while a stored User-Agent it cannot parse stays untouched", async () => {
    stubGet({ ...SETTINGS, musicbrainz_user_agent: "myapp (beta" });
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await chooseRegion(user, "Germany");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({ tmdb_region: "DE", musicbrainz_user_agent: "myapp (beta" });
    await restartWaitEnds();
  });

  it("asks for a country before saving when no region is stored", async () => {
    stubGet({ ...SETTINGS, tmdb_region: "" });
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await user.type(await tmdbKey(user), "fresh-tmdb");
    await user.click(screen.getByRole("button", { name: SAVE }));

    expect(await screen.findByText("Choose a country.")).toBeInTheDocument();
    expect(put.body()).toBeNull();

    await chooseRegion(user, "Germany");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toEqual({
      tmdb_region: "DE",
      musicbrainz_user_agent: "cider/1.0 ( ops@example.com )",
      tmdb_api_key: "fresh-tmdb",
    });
    await restartWaitEnds();
  });

  it("registers its edits under the settings page's plex.metadata guard id by default", async () => {
    stubGet();
    const user = userEvent.setup();
    renderCard();

    await user.type(await tmdbKey(user), "fresh-tmdb");

    await waitFor(() =>
      expect(screen.getByRole("status", { name: "Dirty sources" })).toHaveTextContent(
        /^plex\.metadata$/,
      ),
    );
  });

  it("shows a stored User-Agent without a contact whole", async () => {
    stubGet({ ...SETTINGS, musicbrainz_user_agent: "cider/1.0" });
    const user = userEvent.setup();
    renderCard();

    expect(await contactField(user)).toHaveValue("cider/1.0");
  });

  it("keeps a stored region outside the country list selectable", async () => {
    stubGet({ ...SETTINGS, tmdb_region: "xk" });
    renderCard();

    await openSource(userEvent.setup(), "TMDB");
    expect(await screen.findByRole("combobox", { name: "Region" })).toHaveTextContent("XK");
  });

  it("shows a region outside the country list that the re-read after a restart brings", async () => {
    const user = userEvent.setup();
    let stored: MetadataSettingsView = { ...SETTINGS };
    server.use(
      http.get("/api/metadata-settings", () => HttpResponse.json(stored)),
      http.post("/api/metadata-settings/test", () => HttpResponse.json({ status: "healthy" })),
      http.put("/api/metadata-settings", () => {
        const saved = stored;
        // Another writer stores a region the country list lacks while cider restarts.
        stored = { ...stored, tmdb_region: "xk" };
        return HttpResponse.json(saved);
      }),
    );
    renderCard();

    await user.type(await tmdbKey(user), "fresh-tmdb");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await restartWaitEnds();
    // The save closed the pane.
    await openSource(user, "TMDB");

    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Region" })).toHaveTextContent("XK"),
    );
    expect(screen.queryByText("Unsaved changes")).toBeNull();
  });

  it("shows the region placeholder when the stored region is empty", async () => {
    stubGet({ ...SETTINGS, tmdb_region: "" });
    renderCard();

    await openSource(userEvent.setup(), "TMDB");
    expect(await screen.findByRole("combobox", { name: "Region" })).toHaveTextContent(
      "Choose a country",
    );
  });

  it("ties the region and contact help text to their controls", async () => {
    stubGet();
    const user = userEvent.setup();
    renderCard();

    await openSource(user, "TMDB");
    expect(await screen.findByRole("combobox", { name: "Region" })).toHaveAccessibleDescription(
      "Whose release dates decide when a title counts as available.",
    );
    expect(await contactField(user)).toHaveAccessibleDescription(
      /^MusicBrainz asks every app for a way to reach its operator\./,
    );
  });

  it("sends an explicit null when the stored key is cleared", async () => {
    stubGet();
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await openSource(user, "TMDB");
    await user.click(await screen.findByLabelText("Clear TMDB API key"));
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toMatchObject({ tmdb_api_key: null });
    await restartWaitEnds();
  });

  it("sends a typed value when a key is entered", async () => {
    stubGet();
    const put = capturePut();
    const user = userEvent.setup();
    renderCard();

    await user.type(await tmdbKey(user), "fresh-tmdb");
    await user.click(screen.getByRole("button", { name: SAVE }));

    await waitFor(() => expect(put.body()).not.toBeNull());
    expect(put.body()).toMatchObject({ tmdb_api_key: "fresh-tmdb" });
    await restartWaitEnds();
  });

  it("surfaces a server 400 in the card, not a silent failure", async () => {
    stubGet();
    server.use(
      http.put("/api/metadata-settings", () => apiError(400, "invalid", "Unknown TMDB region")),
    );
    const user = userEvent.setup();
    renderCard();

    await chooseRegion(user, "Germany");
    await user.click(screen.getByRole("button", { name: SAVE }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Unknown TMDB region");
  });

  it("Test probes TMDB as typed, alone, and shows its verdict on its row", async () => {
    const calls = stubGet();
    const user = userEvent.setup();
    renderCard();
    await screen.findAllByText("Healthy");

    await chooseRegion(user, "France");
    await user.type(screen.getByLabelText("TMDB API key"), "candidate-tmdb");
    await user.click(screen.getByRole("button", { name: "Test TMDB" }));

    await waitFor(() => expect(calls.probes).toHaveLength(3));
    expect(calls.probes[2]).toEqual({
      tmdb_region: "FR",
      tmdb_api_key: "candidate-tmdb",
      musicbrainz_user_agent: null,
    });
  });

  it("Test probes MusicBrainz alone, leaving TMDB's key out with a null", async () => {
    const calls = stubGet();
    const user = userEvent.setup();
    renderCard();
    await screen.findAllByText("Healthy");

    await user.type(await contactField(user), "x");
    await user.click(screen.getByRole("button", { name: "Test MusicBrainz" }));

    await waitFor(() => expect(calls.probes).toHaveLength(3));
    expect(calls.probes[2]).toEqual({
      tmdb_region: "US",
      tmdb_api_key: null,
      musicbrainz_user_agent: "cider/1.0 ( ops@example.comx )",
    });
  });

  it("reads TMDB Not set up when Test has no key to probe, saved or typed", async () => {
    const calls = stubGet({ ...SETTINGS, has_tmdb_api_key: false });
    const user = userEvent.setup();
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(1));

    await openSource(user, "TMDB");
    await user.click(screen.getByRole("button", { name: "Test TMDB" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Test TMDB" })).toHaveTextContent(/^Test$/),
    );
    expect(screen.getAllByText("Not set up")).not.toHaveLength(0);
    expect(calls.probes).toHaveLength(1);
  });

  it("reads MusicBrainz Not set up when Test runs with the contact cleared", async () => {
    const calls = stubGet();
    const user = userEvent.setup();
    renderCard();
    await waitFor(() => expect(calls.probes).toHaveLength(2));

    await user.clear(await contactField(user));
    await user.click(screen.getByRole("button", { name: "Test MusicBrainz" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Test MusicBrainz" })).toHaveTextContent(/^Test$/),
    );
    expect(screen.getAllByText("Not set up")).not.toHaveLength(0);
    expect(calls.probes).toHaveLength(2);
  });

  it("shows a rejected credential's detail under the row Test ran for", async () => {
    stubDesktop();
    stubGet();
    const user = userEvent.setup();
    renderCard();
    await screen.findAllByText("Healthy");
    server.use(
      http.post("/api/metadata-settings/test", () =>
        HttpResponse.json({
          status: "unhealthy",
          detail: "could not authenticate to TMDB with the supplied credentials",
        }),
      ),
    );

    await user.click(screen.getByRole("button", { name: "Edit TMDB" }));
    await user.click(screen.getByRole("button", { name: "Test TMDB" }));

    expect(
      await screen.findByText("could not authenticate to TMDB with the supplied credentials"),
    ).toBeInTheDocument();
    // The row's chip and the verdict beside Test.
    expect(screen.getAllByText("Failing")).toHaveLength(2);
    expect(screen.getByText("Healthy")).toBeInTheDocument();
  });

  it("renders no rows until the GET lands", async () => {
    let resolveGet: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      resolveGet = resolve;
    });
    stubGet();
    server.use(
      http.get("/api/metadata-settings", async () => {
        await gate;
        return HttpResponse.json(SETTINGS);
      }),
    );
    renderCard();

    expect(screen.queryByText("TMDB")).not.toBeInTheDocument();
    resolveGet();
    expect(await screen.findByText("TMDB")).toBeInTheDocument();
  });

  it("mounts beside the wizard's copy, which registers under its own guard id", async () => {
    stubGet();
    renderWithProviders(
      <RestartWaitProvider>
        <MetadataCard />
        <MetadataCard guardId="wizard.metadata" />
      </RestartWaitProvider>,
    );

    expect(await screen.findAllByText("TMDB")).toHaveLength(2);
  });
});
