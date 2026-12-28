import { useQuery } from "@tanstack/react-query";
import { Controller, type UseFormReturn } from "react-hook-form";
import { z } from "zod";
import { Tv } from "lucide-react";

import { api, errorMessage } from "@/lib/api";
import type { PlexSectionView, PlexSettingsView, UpdatePlexSettingsRequest } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { applySecret } from "@/lib/secret";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { connectionChip } from "@/lib/status/connections";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { StatusChip } from "@/components/primitives/status-chip";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { EditPaneRow, RowSection } from "@/components/blocks/edit-pane";
import { useEditPane } from "@/components/blocks/edit-pane-state";
import { HomeNetworkAsk } from "@/components/blocks/home-network-ask";
import { SavedPill } from "@/components/blocks/saved-pill";
import { ClearableSecretField } from "@/components/blocks/secret-field";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { runProbe, type ProbeResult } from "@/lib/normalizeProbe";
import {
  checkAsksForHome,
  rowReason,
  saveOrAsk,
  serverHost,
  standingError,
  useConnectionCheck,
  type ServerProbed,
} from "@/routes/admin/settings/connection-check";
import { CheckReason, KvRow } from "@/routes/admin/settings/connection-rows";
import { RestartSaveBar, SettingsLoad } from "@/routes/admin/settings/restart-form";
import { useRestartSettingsForm } from "@/routes/admin/settings/useRestartSettingsForm";

const schema = z.object({
  url: z.string(),
  token: z.string(),
  replaceToken: z.boolean(),
  clearToken: z.boolean(),
  moviesSection: z.string(),
  seriesSection: z.string(),
  musicSection: z.string(),
  genresAndCovers: z.boolean(),
});

type FormValues = z.infer<typeof schema>;
type PlexForm = UseFormReturn<FormValues>;

function toValues(settings: PlexSettingsView): FormValues {
  return {
    url: settings.url ?? "",
    token: "",
    replaceToken: false,
    clearToken: false,
    moviesSection: settings.movies_section ?? "",
    seriesSection: settings.series_section ?? "",
    musicSection: settings.music_section ?? "",
    genresAndCovers: settings.genres_and_covers,
  };
}

function nullable(value: string): string | null {
  return value.trim() === "" ? null : value.trim();
}

function buildBody(values: FormValues): UpdatePlexSettingsRequest {
  let body: UpdatePlexSettingsRequest = {
    url: nullable(values.url),
    movies_section: nullable(values.moviesSection),
    series_section: nullable(values.seriesSection),
    music_section: nullable(values.musicSection),
    genres_and_covers: values.genresAndCovers,
  };
  body = applySecret(body, "token", values.token);
  if (values.clearToken) body = { ...body, token: null };
  return body;
}

const SECTION_FIELDS = [
  { name: "moviesSection", id: "plex-movies-section", label: "Movies", kind: "movies" },
  { name: "seriesSection", id: "plex-series-section", label: "Series", kind: "series" },
  { name: "musicSection", id: "plex-music-section", label: "Music", kind: "music" },
] as const;

// Radix Select reserves the empty string, so "no library" needs its own value.
const NO_SECTION = "none";

interface PlexCheck extends ServerProbed {
  readonly sections: readonly PlexSectionView[] | null;
  readonly listError: string | null;
}

function failedCheck(result: ProbeResult, url: string): PlexCheck {
  return { result, url, sections: null, listError: null };
}

async function checkPlex(body: UpdatePlexSettingsRequest): Promise<PlexCheck> {
  const url = body.url ?? "";
  const result = await runProbe(() => api.testPlexSettings(body));
  if (!result.ok) {
    return failedCheck(result, url);
  }
  try {
    return { result, url, sections: await api.plexSections(body), listError: null };
  } catch (err) {
    return {
      result,
      url,
      sections: null,
      listError: errorMessage(err, "The server's libraries could not be listed."),
    };
  }
}

function sectionName(section: PlexSectionView): string {
  return section.title === "" ? `Library ${section.key}` : section.title;
}

function sectionOptions(
  sections: readonly PlexSectionView[] | null,
  kind: PlexSectionView["kind"],
  current: string,
): { value: string; label: string }[] {
  const options = (sections ?? [])
    .filter((section) => section.kind === kind)
    .map((section) => ({ value: section.key, label: sectionName(section) }));
  if (current === "" || options.some((option) => option.value === current)) return options;
  const elsewhere = sections?.find((section) => section.key === current);
  const label =
    sections === null
      ? `Library ${current}`
      : elsewhere === undefined
        ? `Library ${current}, not on this server`
        : `${sectionName(elsewhere)}, a ${elsewhere.kind} library`;
  return [{ value: current, label }, ...options];
}

// A library with no choice made takes the server's when it has exactly one of the kind.
function takeOnlyLibraries(form: PlexForm, sections: readonly PlexSectionView[]) {
  for (const { name, kind } of SECTION_FIELDS) {
    const [only, ...others] = sections.filter((section) => section.kind === kind);
    if (only !== undefined && others.length === 0 && form.getValues(name) === "") {
      form.setValue(name, only.key, { shouldDirty: true });
    }
  }
}

function savedLibraryNames(
  settings: PlexSettingsView,
  sections: readonly PlexSectionView[] | null | undefined,
): string {
  const saved = [settings.movies_section, settings.series_section, settings.music_section];
  return (sections ?? [])
    .filter((section) => saved.includes(section.key))
    .map(sectionName)
    .join(", ");
}

function LibrarySelect({
  form,
  field: spec,
  sections,
}: {
  form: PlexForm;
  field: (typeof SECTION_FIELDS)[number];
  sections: readonly PlexSectionView[] | null;
}) {
  return (
    <Controller
      control={form.control}
      name={spec.name}
      render={({ field }) => {
        const current = field.value.trim();
        return (
          <Select
            value={current === "" ? NO_SECTION : current}
            onValueChange={(next) => field.onChange(next === NO_SECTION ? "" : next)}
            disabled={sections === null}
          >
            <SelectTrigger id={spec.id} className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={NO_SECTION}>Don&apos;t refresh</SelectItem>
              {sectionOptions(sections, spec.kind, current).map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        );
      }}
    />
  );
}

function LibrariesNote({ check }: { check: PlexCheck | undefined }) {
  if (check?.listError) {
    return (
      <p role="alert" className="text-small text-status-failed">
        Couldn&apos;t list the server&apos;s libraries: {check.listError}
      </p>
    );
  }
  return check?.sections ? null : (
    <p className="text-small text-muted-foreground">Test lists the server&apos;s libraries.</p>
  );
}

function LooksSwitch({ form }: { form: PlexForm }) {
  return (
    <label htmlFor="plex-looks" className="flex items-start justify-between gap-4">
      <span className="flex min-w-0 flex-col gap-1">
        <span id="plex-looks-label" className="text-body font-medium">
          Genres and sharper covers
        </span>
        <span id="plex-looks-help" className="text-small text-muted-foreground">
          Writes each album&apos;s genres into Plex, in place of Plex&apos;s own, and swaps covers
          under 500 pixels for sharper ones.
        </span>
      </span>
      <span className="flex min-h-11 shrink-0 items-center lg:min-h-6">
        <Controller
          control={form.control}
          name="genresAndCovers"
          render={({ field }) => (
            <Switch
              id="plex-looks"
              checked={field.value}
              onCheckedChange={field.onChange}
              onBlur={field.onBlur}
              aria-labelledby="plex-looks-label"
              aria-describedby="plex-looks-help"
            />
          )}
        />
      </span>
    </label>
  );
}

function TokenField({ form, hasToken }: { form: PlexForm; hasToken: boolean }) {
  const replacing = form.watch("replaceToken");
  if (hasToken && !replacing) {
    return (
      <div className="flex flex-col gap-1.5">
        <span className="text-body font-medium">Token</span>
        <div className="flex flex-wrap items-center gap-2">
          <SavedPill />
          <Button
            type="button"
            variant="outline"
            className="max-lg:h-11"
            onClick={() => form.setValue("replaceToken", true, { shouldDirty: true })}
          >
            Replace
          </Button>
        </div>
      </div>
    );
  }
  return (
    <ClearableSecretField
      control={form.control}
      name="token"
      clearName="clearToken"
      label="Plex token"
      clearLabel="Remove the saved token"
      clearAriaLabel="Clear Plex token"
      hasSecret={hasToken}
      onClear={() => form.setValue("token", "")}
    />
  );
}

interface PlexSettingsOptions {
  guardId: GuardId;
  onSaved?: (() => void) | undefined;
  onSavingChange?: ((saving: boolean) => void) | undefined;
}

function usePlexSettings({ guardId, onSaved, onSavingChange }: PlexSettingsOptions) {
  const settingsQuery = useQuery(queries.plexSettings());
  const settings = settingsQuery.data;
  const connection = useConnectionCheck({
    target: "plex",
    saved: settings?.url && settings.has_token ? buildBody(toValues(settings)) : null,
    probe: checkPlex,
  });
  const plexForm = useRestartSettingsForm(
    {
      guardId,
      guardLabel: "Plex",
      schema,
      query: settingsQuery,
      toValues,
      fetchFresh: () => api.getPlexSettings(),
      save: (values) =>
        saveOrAsk(
          () => api.updatePlexSettings(buildBody(values)),
          (result) => connection.saveRefused(failedCheck(result, values.url)),
        ),
      invalidate: [queryKeys.plexSettings()],
      onSaved: () => {
        connection.reset();
        onSaved?.();
      },
    },
    onSavingChange,
  );
  const discard = () => {
    plexForm.discard();
    connection.reset();
  };
  return {
    settingsQuery,
    settings,
    connection,
    plexForm: { ...plexForm, saveError: standingError(plexForm.saveError, connection.check) },
    discard,
  };
}

type PlexSettings = ReturnType<typeof usePlexSettings>;

function PlexFields({ plex, settings }: { plex: PlexSettings; settings: PlexSettingsView }) {
  const { form, isReady } = plex.plexForm;
  const { connection } = plex;
  const sections = connection.latest?.sections ?? null;
  const testForm = async () => {
    const check = await connection.test(() => checkPlex(buildBody(form.getValues())));
    if (check?.sections && !settings.url) {
      takeOnlyLibraries(form, check.sections);
    }
  };
  // testForm never rejects: a failed probe is the verdict it shows.
  const handleTest = () => void testForm();
  const handleAllowed = () =>
    connection.runAgain({
      // handleSubmit never rejects; a failed save lands in plexForm.saveError, which the bar shows.
      save: () => void plex.plexForm.handleSubmit(),
      retest: handleTest,
    });
  return (
    <>
      <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="plex-url">Server</Label>
          <Input id="plex-url" placeholder="http://192.0.2.10:32400" {...form.register("url")} />
        </div>
        <TokenField form={form} hasToken={settings.has_token} />
      </div>
      <fieldset className="flex flex-col gap-2">
        <legend className="mb-2 text-body font-medium">Libraries</legend>
        <div className="grid gap-3 lg:grid-cols-3">
          {SECTION_FIELDS.map((spec) => (
            <div key={spec.name} className="flex min-w-0 flex-col gap-1">
              <Label htmlFor={spec.id} className="font-normal text-muted-foreground">
                {spec.label}
              </Label>
              <LibrarySelect form={form} field={spec} sections={sections} />
            </div>
          ))}
        </div>
        <LibrariesNote check={connection.latest} />
      </fieldset>
      <LooksSwitch form={form} />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <Button
          type="button"
          variant="outline"
          className={`${DESKTOP_ROW_ACTION} max-lg:h-11`}
          disabled={connection.testing || !isReady}
          onClick={handleTest}
        >
          {connection.testing ? "Testing…" : "Test"}
        </Button>
        <span className="flex items-center gap-1.5 text-small">
          <StatusChip status={connectionChip(connection.check, "server")} variant="line" />
          {sections === null ? null : (
            <span className="text-muted-foreground">
              · {formatCountOf(sections.length, { one: "library", many: "libraries" })}
            </span>
          )}
        </span>
      </div>
      {connection.latest && checkAsksForHome(connection.check) ? (
        <HomeNetworkAsk url={connection.latest.url} onAllowed={handleAllowed} />
      ) : null}
    </>
  );
}

const LOAD_FAILED = "Couldn't load the Plex settings.";

export interface PlexCardProps {
  /** Called with `true` when a save starts and `false` when it settles, whatever the outcome. */
  onSavingChange?: (saving: boolean) => void;
  /** The unsaved-changes guard id; the settings page's `plex.plex-server` by default. */
  guardId?: GuardId;
}

/**
 * Plex as the setup wizard shows it: the connection's status, then the form's
 * fields open. Saving restarts cider.
 */
export function PlexCard({ onSavingChange, guardId = "plex.plex-server" }: PlexCardProps) {
  const plex = usePlexSettings({ guardId, onSavingChange });
  return (
    <SettingsGroup anchor="plex-server" title="Plex" drawn>
      <SettingsLoad
        query={plex.settingsQuery}
        isReady={plex.plexForm.isReady}
        loading={<Skeleton aria-hidden className="h-60 w-full rounded-lg" />}
        fallback={LOAD_FAILED}
      >
        {(settings) => (
          // handleSubmit never rejects; a failed save lands in plexForm.saveError, which the bar shows.
          <form
            onSubmit={(event) => void plex.plexForm.handleSubmit(event)}
            className="flex flex-col gap-3"
          >
            <div className={SETTINGS_CARD}>
              <div>
                <KvRow label="Status">
                  <StatusChip
                    status={connectionChip(plex.connection.check, "server")}
                    className="h-auto min-h-6 whitespace-normal"
                  />
                </KvRow>
                {checkAsksForHome(plex.connection.check) ? null : (
                  <CheckReason
                    check={plex.connection.check}
                    kind="server"
                    className="-mt-1 px-4 pb-3"
                  />
                )}
              </div>
              <div className="flex flex-col gap-4 p-4">
                <PlexFields plex={plex} settings={settings} />
              </div>
            </div>
            <RestartSaveBar form={plex.plexForm} onDiscard={plex.discard} />
          </form>
        )}
      </SettingsLoad>
    </SettingsGroup>
  );
}

/**
 * Settings › Media servers' Plex row: its status chip, the server and the
 * libraries it refreshes, and Edit opening the form in place. Saving restarts
 * cider, and the pane closes once it is back.
 */
export function PlexRow() {
  const pane = useEditPane("plex-server");
  const plex = usePlexSettings({ guardId: "plex.plex-server", onSaved: pane.close });
  const settings = plex.settings;
  const host = settings?.url ? serverHost(settings.url) : null;
  const names =
    settings === undefined ? "" : savedLibraryNames(settings, plex.connection.latest?.sections);
  return (
    <RowSection anchor="plex-server" title="Plex">
      <SettingsLoad
        query={plex.settingsQuery}
        isReady={plex.plexForm.isReady}
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-none" />}
        fallback={LOAD_FAILED}
      >
        {(loaded) => (
          // handleSubmit never rejects; a failed save lands in plexForm.saveError, which the bar shows.
          <form onSubmit={(event) => void plex.plexForm.handleSubmit(event)}>
            <EditPaneRow
              icon={Tv}
              title="Plex"
              chip={connectionChip(plex.connection.check, "server")}
              {...(host === null
                ? {}
                : {
                    facts: (
                      <>
                        <span className="font-mono">{host.withPort}</span>
                        {names === "" ? null : ` · ${names}`}
                      </>
                    ),
                    phoneFacts: host.name,
                  })}
              reason={rowReason(plex.connection.check, pane)}
              editLabel={loaded.url ? "Edit" : "Connect"}
              pane={pane}
              isDirty={plex.plexForm.isDirty}
              onDiscard={plex.discard}
            >
              <PlexFields plex={plex} settings={loaded} />
              <RestartSaveBar form={plex.plexForm} onDiscard={plex.discard} />
            </EditPaneRow>
          </form>
        )}
      </SettingsLoad>
    </RowSection>
  );
}
