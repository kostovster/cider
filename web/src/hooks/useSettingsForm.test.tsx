import { describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, useQuery } from "@tanstack/react-query";
import { Link } from "react-router";
import { http, HttpResponse } from "msw";
import { z } from "zod";

import { api, ApiError } from "@/lib/api";
import type { MetadataSettingsView } from "@/lib/api";
import { RestartTimedOut } from "@/lib/restart";
import { applySecret } from "@/lib/secret";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { SaveBar } from "@/components/blocks/save-bar";
import { useSettingsForm } from "@/hooks/useSettingsForm";
import { apiError } from "@/test/fixtures";

const ROW: MetadataSettingsView = {
  has_tmdb_api_key: true,
  musicbrainz_user_agent: "cider/1",
  tmdb_region: "US",
  updated_at: 1,
};

interface MetadataBackend {
  row: MetadataSettingsView;
  puts: Array<Record<string, unknown>>;
}

function serveMetadata(
  onPut: (body: Record<string, unknown>) => Response | null = () => null,
): MetadataBackend {
  const backend: MetadataBackend = { row: { ...ROW }, puts: [] };
  server.use(
    http.get("/api/metadata-settings", () => HttpResponse.json(backend.row)),
    http.put("/api/metadata-settings", async ({ request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      backend.puts.push(body);
      const failure = onPut(body);
      if (failure) {
        return failure;
      }
      backend.row = {
        ...backend.row,
        tmdb_region: String(body.tmdb_region),
        has_tmdb_api_key: backend.row.has_tmdb_api_key || "tmdb_api_key" in body,
      };
      return HttpResponse.json(backend.row);
    }),
  );
  return backend;
}

const schema = z.object({
  tmdbRegion: z.string().regex(/^[A-Za-z]{2}$/, "Two-letter region"),
  tmdbApiKey: z.string(),
});

type RegionErrors = { tmdbRegion?: string; tmdbApiKey?: string } | null;

function mapRegionRejection(err: unknown): RegionErrors {
  return err instanceof ApiError && err.status === 400 ? { tmdbRegion: err.message } : null;
}

function MetadataForm({
  onSaved,
  mapServerError = mapRegionRejection,
  saveFailure,
}: {
  onSaved?: (saved: MetadataSettingsView) => void;
  mapServerError?: (err: unknown) => RegionErrors;
  saveFailure?: Error | undefined;
}) {
  const query = useQuery({
    queryKey: queryKeys.metadataSettings(),
    queryFn: ({ signal }) => api.getMetadataSettings(signal),
  });
  const settings = useSettingsForm({
    guardId: "plex.plex-server",
    guardLabel: "Metadata providers",
    schema,
    query,
    toValues: (row) => ({ tmdbRegion: row.tmdb_region, tmdbApiKey: "" }),
    save: (values, fresh) =>
      saveFailure
        ? Promise.reject(saveFailure)
        : api.updateMetadataSettings(
            applySecret(
              {
                tmdb_region: values.tmdbRegion,
                musicbrainz_user_agent: fresh.musicbrainz_user_agent ?? null,
              },
              "tmdb_api_key",
              values.tmdbApiKey,
            ),
          ),
    fetchFresh: () => api.getMetadataSettings(),
    invalidate: [queryKeys.metadataSettings()],
    mapServerError,
    ...(onSaved ? { onSaved } : {}),
  });
  const { register, formState } = settings.form;
  return (
    <form onSubmit={(event) => void settings.submit(event)}>
      <label>
        TMDB region
        <input {...register("tmdbRegion")} />
      </label>
      {formState.errors.tmdbRegion ? <p>{formState.errors.tmdbRegion.message}</p> : null}
      <label>
        TMDB API key
        <input {...register("tmdbApiKey")} />
      </label>
      <SaveBar
        isDirty={settings.isDirty}
        isSaving={settings.isSaving}
        error={settings.saveError}
        onDiscard={settings.discard}
      />
      <Link to="/elsewhere">Leave</Link>
      <p data-testid="stored-region">{query.data?.tmdb_region}</p>
    </form>
  );
}

function renderForm(
  opts: {
    onSaved?: (saved: MetadataSettingsView) => void;
    mapServerError?: (err: unknown) => RegionErrors;
    saveFailure?: Error;
    queryClient?: QueryClient;
  } = {},
) {
  const queryClient =
    opts.queryClient ?? new QueryClient({ defaultOptions: { queries: { retry: false } } });
  renderWithProviders(
    <MetadataForm
      {...(opts.onSaved ? { onSaved: opts.onSaved } : {})}
      {...(opts.mapServerError ? { mapServerError: opts.mapServerError } : {})}
      saveFailure={opts.saveFailure}
    />,
    ["/admin/settings/sources"],
    { queryClient },
  );
  return queryClient;
}

async function region(): Promise<HTMLInputElement> {
  const input = screen.getByLabelText<HTMLInputElement>("TMDB region");
  await waitFor(() => expect(input).toHaveValue("US"));
  return input;
}

function saveButton(): HTMLElement {
  return screen.getByRole("button", { name: "Save" });
}

// The save bar, and with it Save, shows only while the form is dirty.
function expectClean() {
  expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
}

function held(): { gate: Promise<void>; release: () => void } {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { gate, release };
}

describe("useSettingsForm", () => {
  it("keeps Save disabled until the form is edited", async () => {
    const user = userEvent.setup();
    serveMetadata();
    renderForm();

    const input = await region();
    expectClean();
    await user.clear(input);
    await user.type(input, "GB");

    expect(saveButton()).toBeEnabled();
  });

  it("stays clean while the row is still loading", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    const load = held();
    server.use(
      http.get("/api/metadata-settings", async () => {
        await load.gate;
        return HttpResponse.json(backend.row);
      }),
    );
    renderForm();

    await user.type(screen.getByLabelText("TMDB region"), "G");

    expectClean();
    load.release();
    await region();
  });

  it("re-baselines from a refetch while the form is clean", async () => {
    const backend = serveMetadata();
    const queryClient = renderForm();
    const input = await region();

    backend.row = { ...backend.row, tmdb_region: "DE" };
    await queryClient.invalidateQueries({ queryKey: queryKeys.metadataSettings() });

    await waitFor(() => expect(input).toHaveValue("DE"));
    expectClean();
  });

  it("does not clobber an edit when the row refetches while dirty", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    const queryClient = renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    backend.row = { ...backend.row, tmdb_region: "DE" };
    await queryClient.invalidateQueries({ queryKey: queryKeys.metadataSettings() });

    await waitFor(() => expect(screen.getByTestId("stored-region")).toHaveTextContent("DE"));
    expect(input).toHaveValue("GB");
    expect(saveButton()).toBeEnabled();
  });

  it("shows the row that refetched while dirty once the edit is discarded", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    const queryClient = renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    backend.row = { ...backend.row, tmdb_region: "DE" };
    await queryClient.invalidateQueries({ queryKey: queryKeys.metadataSettings() });
    await waitFor(() => expect(screen.getByTestId("stored-region")).toHaveTextContent("DE"));
    await user.click(screen.getByRole("button", { name: "Discard" }));

    await waitFor(() => expect(input).toHaveValue("DE"));
    expectClean();
  });

  it("keeps the saved row as the baseline over a row that refetched while dirty", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    const queryClient = renderForm();
    const input = await region();
    server.use(
      http.get("/api/metadata-settings", () =>
        backend.puts.length > 0
          ? apiError(500, "internal", "down")
          : HttpResponse.json(backend.row),
      ),
    );

    await user.clear(input);
    await user.type(input, "GB");
    backend.row = { ...backend.row, tmdb_region: "DE" };
    await queryClient.invalidateQueries({ queryKey: queryKeys.metadataSettings() });
    await waitFor(() => expect(screen.getByTestId("stored-region")).toHaveTextContent("DE"));
    await user.click(saveButton());

    await waitFor(() =>
      expect(queryClient.getQueryState(queryKeys.metadataSettings())?.status).toBe("error"),
    );
    expect(input).toHaveValue("GB");
    expectClean();
  });

  it("hands save a row fetched from the API right before the write", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    renderForm();
    const input = await region();

    backend.row = { ...backend.row, musicbrainz_user_agent: "cider/2" };
    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).toEqual({ tmdb_region: "GB", musicbrainz_user_agent: "cider/2" });
  });

  it("re-baselines to the saved row and refreshes the section's query", async () => {
    const user = userEvent.setup();
    serveMetadata();
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    await waitFor(expectClean);
    expect(input).toHaveValue("GB");
    await waitFor(() => expect(screen.getByTestId("stored-region")).toHaveTextContent("GB"));
  });

  it("keeps an edit typed while the save is in flight, and stays dirty", async () => {
    const user = userEvent.setup();
    serveMetadata();
    const write = held();
    server.use(
      http.put("/api/metadata-settings", async ({ request }) => {
        const body = (await request.json()) as Record<string, unknown>;
        await write.gate;
        return HttpResponse.json({ ...ROW, tmdb_region: String(body.tmdb_region) });
      }),
    );
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Saving…"));
    await user.clear(input);
    await user.type(input, "FR");
    write.release();

    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Unsaved changes"));
    expect(input).toHaveValue("FR");
    expect(saveButton()).toBeEnabled();
  });

  it("calls onSaved with the saved row", async () => {
    const user = userEvent.setup();
    serveMetadata();
    const onSaved = vi.fn();
    renderForm({ onSaved });
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
    expect(onSaved).toHaveBeenCalledWith({ ...ROW, tmdb_region: "GB" });
  });

  it("sends a typed secret once, then shows the secret field blank again", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    renderForm();
    await region();
    const key = screen.getByLabelText("TMDB API key");

    expect(key).toHaveValue("");
    await user.type(key, "tmdb-secret");
    await user.click(saveButton());

    await waitFor(expectClean);
    expect(backend.puts[0]).toHaveProperty("tmdb_api_key", "tmdb-secret");
    expect(key).toHaveValue("");
  });

  it("omits an untouched secret from the write", async () => {
    const user = userEvent.setup();
    const backend = serveMetadata();
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    await waitFor(() => expect(backend.puts).toHaveLength(1));
    expect(backend.puts[0]).not.toHaveProperty("tmdb_api_key");
  });

  it("puts a mapped server rejection on its field and stays dirty", async () => {
    const user = userEvent.setup();
    serveMetadata(() => apiError(400, "validation", "unknown region ZZ"));
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "ZZ");
    await user.click(saveButton());

    expect(await screen.findByText("unknown region ZZ")).toBeInTheDocument();
    expect(saveButton()).toBeEnabled();
  });

  it("shows an unmapped failure as the form's error", async () => {
    const user = userEvent.setup();
    serveMetadata(() => apiError(500, "internal", "disk full"));
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    expect(await screen.findByRole("alert")).toHaveTextContent("disk full");
  });

  it("shows the failure as the form's error when the mapper names no field", async () => {
    const user = userEvent.setup();
    serveMetadata(() => apiError(400, "validation", "unknown region ZZ"));
    renderForm({ mapServerError: () => ({}) });
    const input = await region();

    await user.clear(input);
    await user.type(input, "ZZ");
    await user.click(saveButton());

    expect(await screen.findByRole("alert")).toHaveTextContent("unknown region ZZ");
  });

  it("shows a restart that timed out as the form's error", async () => {
    const user = userEvent.setup();
    serveMetadata();
    renderForm({ saveFailure: new RestartTimedOut() });
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(saveButton());

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "cider did not come back within 90 seconds; check its logs",
    );
  });

  it("discard returns the form to its baseline", async () => {
    const user = userEvent.setup();
    serveMetadata();
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(screen.getByRole("button", { name: "Discard" }));

    expect(input).toHaveValue("US");
    expectClean();
  });

  it("guards navigation away while dirty under its label", async () => {
    const user = userEvent.setup();
    serveMetadata();
    renderForm();
    const input = await region();

    await user.clear(input);
    await user.type(input, "GB");
    await user.click(screen.getByRole("link", { name: "Leave" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toHaveTextContent("You have unsaved changes in: Metadata providers.");
  });
});
