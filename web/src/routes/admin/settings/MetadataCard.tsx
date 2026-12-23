import { memo, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { Controller, type UseFormReturn } from "react-hook-form";
import { z } from "zod";
import { Disc3, Film, type LucideIcon } from "lucide-react";

import { api } from "@/lib/api";
import type { MetadataSettingsView, UpdateMetadataSettingsRequest } from "@/lib/api";
import { countries, type Country } from "@/lib/countries";
import { applySecret } from "@/lib/secret";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { connectionChip } from "@/lib/status/connections";
import { useLayout } from "@/hooks/useLayout";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { EditPaneRow } from "@/components/blocks/edit-pane";
import { useEditPane } from "@/components/blocks/edit-pane-state";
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
import { runProbe } from "@/lib/normalizeProbe";
import {
  checkReason,
  useConnectionCheck,
  type Probed,
} from "@/routes/admin/settings/connection-check";
import { RestartSaveBar, SettingsLoad } from "@/routes/admin/settings/restart-form";
import { useRestartSettingsForm } from "@/routes/admin/settings/useRestartSettingsForm";

const COUNTRIES = countries();
const TMDB_KEY_PAGE = "https://www.themoviedb.org/settings/api";

// The capture excludes parentheses so the match stays linear on any stored value; whitespace is trimmed afterwards rather than by overlapping `\s*` groups.
const CONTACT_IN_USER_AGENT = /\(([^()]*)\)\s*$/;

// `loadedContact` is the contact the form was seeded with. It is never edited: it lets validation and the save tell a changed contact from one left as loaded, so a stored User-Agent the parser cannot read never blocks saving other fields.
const schema = z
  .object({
    tmdbRegion: z.string().regex(/^[A-Z]{2}$/, "Choose a country."),
    musicbrainzContact: z.string(),
    loadedContact: z.string(),
    tmdbApiKey: z.string(),
    clearTmdbApiKey: z.boolean(),
  })
  .refine(
    (values) =>
      !contactChanged(values.musicbrainzContact, values.loadedContact) ||
      !/[()]/.test(values.musicbrainzContact),
    {
      path: ["musicbrainzContact"],
      message: "Enter only the contact, without parentheses.",
    },
  );

type FormValues = z.infer<typeof schema>;

// A User-Agent with no parenthesised contact is shown whole, so nothing stored is hidden.
function contactOf(userAgent: string | null | undefined): string {
  if (userAgent == null) return "";
  return (CONTACT_IN_USER_AGENT.exec(userAgent)?.[1] ?? userAgent).trim();
}

function contactChanged(contact: string, loaded: string): boolean {
  return contact.trim() !== loaded.trim();
}

// Judged against the loaded contact, so a contact another writer changed since then is echoed rather than reverted when this one is untouched.
function userAgentFor(
  contact: string,
  loaded: string,
  stored: string | null | undefined,
): string | null {
  const trimmed = contact.trim();
  if (!contactChanged(contact, loaded)) return stored ?? null;
  if (trimmed === "") return null;
  const match = stored == null ? null : CONTACT_IN_USER_AGENT.exec(stored);
  if (stored == null || match === null) return `cider ( ${trimmed} )`;
  return `${stored.slice(0, match.index)}( ${trimmed} )`;
}

function toValues(settings: MetadataSettingsView): FormValues {
  const contact = contactOf(settings.musicbrainz_user_agent);
  return {
    tmdbRegion: settings.tmdb_region.toUpperCase(),
    musicbrainzContact: contact,
    loadedContact: contact,
    tmdbApiKey: "",
    clearTmdbApiKey: false,
  };
}

function buildBody(
  values: FormValues,
  stored: MetadataSettingsView,
): UpdateMetadataSettingsRequest {
  let body: UpdateMetadataSettingsRequest = {
    tmdb_region: values.tmdbRegion,
    musicbrainz_user_agent: userAgentFor(
      values.musicbrainzContact,
      values.loadedContact,
      stored.musicbrainz_user_agent,
    ),
  };
  body = applySecret(body, "tmdb_api_key", values.tmdbApiKey);
  if (values.clearTmdbApiKey) body = { ...body, tmdb_api_key: null };
  return body;
}

// A stored region outside the list stays selectable, so the picker never shows it blank. An empty one gets no option: Radix rejects an empty item value, so the picker shows its placeholder instead.
function regionOptions(current: string): readonly Country[] {
  return current === "" || COUNTRIES.some((country) => country.code === current)
    ? COUNTRIES
    : [{ code: current, name: current }, ...COUNTRIES];
}

type MetadataForm = UseFormReturn<FormValues>;
type Source = "tmdb" | "musicbrainz";

const SOURCE_NAMES = { tmdb: "TMDB", musicbrainz: "MusicBrainz" } as const satisfies Record<
  Source,
  string
>;

interface SourceFacts {
  icon: LucideIcon;
  facts: ReactNode;
  phoneFacts: ReactNode;
  fields: ReactNode;
}

function regionName(code: string): string {
  return COUNTRIES.find((country) => country.code === code.toUpperCase())?.name ?? code;
}

// The probe of one source alone: the other is left out of the body, so the server skips it.
function sourceBody(
  source: Source,
  body: UpdateMetadataSettingsRequest,
): UpdateMetadataSettingsRequest {
  return source === "tmdb"
    ? { ...body, musicbrainz_user_agent: null }
    : { ...body, tmdb_api_key: null };
}

async function checkSource(body: UpdateMetadataSettingsRequest): Promise<Probed> {
  return { result: await runProbe(() => api.testMetadataSettings(body)) };
}

// The server passes a probe that holds nothing for its source to check.
function nothingToProbe({
  source,
  body,
  stored,
}: {
  source: Source;
  body: UpdateMetadataSettingsRequest;
  stored: MetadataSettingsView;
}): boolean {
  return source === "tmdb"
    ? body.tmdb_api_key === null || (body.tmdb_api_key === undefined && !stored.has_tmdb_api_key)
    : body.musicbrainz_user_agent == null;
}

function savedBody(settings: MetadataSettingsView): UpdateMetadataSettingsRequest {
  return {
    tmdb_region: settings.tmdb_region,
    musicbrainz_user_agent: settings.musicbrainz_user_agent ?? null,
  };
}

// Every render of the form (each keystroke in the key field) would otherwise
// re-render the ~250 country options; they change only with the region.
const RegionSelect = memo(function RegionSelect({
  value,
  onChange,
}: {
  value: string;
  onChange: (code: string) => void;
}) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger
        id="metadata-tmdb-region"
        aria-describedby="metadata-tmdb-region-help"
        className="w-full lg:w-64"
      >
        <SelectValue placeholder="Choose a country" />
      </SelectTrigger>
      <SelectContent>
        {regionOptions(value).map((country) => (
          <SelectItem key={country.code} value={country.code}>
            {country.name}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
});

function TmdbFields({ form, hasSecret }: { form: MetadataForm; hasSecret: boolean }) {
  const regionError = form.formState.errors.tmdbRegion?.message;
  return (
    <>
      <ClearableSecretField
        control={form.control}
        name="tmdbApiKey"
        clearName="clearTmdbApiKey"
        label="TMDB API key"
        clearLabel="Remove the saved key"
        clearAriaLabel="Clear TMDB API key"
        hasSecret={hasSecret}
        onClear={() => form.setValue("tmdbApiKey", "")}
        className="w-full"
        labelAction={
          hasSecret ? null : (
            <a
              href={TMDB_KEY_PAGE}
              target="_blank"
              rel="noreferrer"
              className="-my-3 inline-flex min-h-11 items-center rounded-sm text-small text-link underline-offset-4 hover:underline focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none lg:my-0 lg:min-h-0"
            >
              Get a free key
            </a>
          )
        }
      />
      <div className="flex w-full flex-col gap-1.5">
        <Label htmlFor="metadata-tmdb-region">Region</Label>
        <Controller
          control={form.control}
          name="tmdbRegion"
          render={({ field }) => <RegionSelect value={field.value} onChange={field.onChange} />}
        />
        <p id="metadata-tmdb-region-help" className="text-small text-muted-foreground">
          Whose release dates decide when a title counts as available.
        </p>
        {regionError === undefined ? null : (
          <p role="alert" className="text-small text-status-failed">
            {regionError}
          </p>
        )}
      </div>
    </>
  );
}

function MusicBrainzFields({ form }: { form: MetadataForm }) {
  const error = form.formState.errors.musicbrainzContact?.message;
  return (
    <div className="flex w-full flex-col gap-1.5">
      <Label htmlFor="metadata-musicbrainz-contact">Contact email</Label>
      <div className="flex w-full flex-col gap-2">
        <Input
          id="metadata-musicbrainz-contact"
          inputMode="email"
          autoComplete="email"
          placeholder="you@example.com"
          aria-describedby="metadata-musicbrainz-contact-help"
          className="lg:max-w-105"
          {...form.register("musicbrainzContact")}
        />
        <p id="metadata-musicbrainz-contact-help" className="text-small text-muted-foreground">
          MusicBrainz asks every app for a way to reach its operator. The music library stays off
          until one is set.
        </p>
        {error === undefined ? null : (
          <p role="alert" className="text-small text-status-failed">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

function useSourceCheck(source: Source, settings: MetadataSettingsView | undefined) {
  const configured =
    source === "tmdb"
      ? settings?.has_tmdb_api_key === true
      : Boolean(settings?.musicbrainz_user_agent);
  return useConnectionCheck({
    target: source,
    saved: settings !== undefined && configured ? sourceBody(source, savedBody(settings)) : null,
    probe: checkSource,
  });
}

export interface MetadataCardProps {
  onSaved?: () => void;
  /** Called with `true` when a save starts and `false` when it settles, whatever the outcome. */
  onSavingChange?: (saving: boolean) => void;
  /** The unsaved-changes guard id; the settings page's `plex.metadata` by default. */
  guardId?: GuardId;
  /** Whether both sources' fields are open from the start. */
  startOpen?: boolean;
}

/**
 * Settings › Media servers › Metadata, shown the same in the setup wizard: TMDB
 * and MusicBrainz, each a row with its status whose Edit opens its fields, Test
 * and verdict in place. The two share one form; saving restarts cider.
 */
export function MetadataCard({
  onSaved,
  onSavingChange,
  guardId = "plex.metadata",
  startOpen = false,
}: MetadataCardProps) {
  const layout = useLayout();
  // Both open on a link to #metadata, the anchor the two share.
  const panes = {
    tmdb: useEditPane("metadata", startOpen),
    musicbrainz: useEditPane("metadata", startOpen),
  };
  const settingsQuery = useQuery(queries.metadataSettings());
  const settings = settingsQuery.data;
  const checks = {
    tmdb: useSourceCheck("tmdb", settings),
    musicbrainz: useSourceCheck("musicbrainz", settings),
  };
  const resetChecks = () => {
    checks.tmdb.reset();
    checks.musicbrainz.reset();
  };
  const metadataForm = useRestartSettingsForm(
    {
      guardId,
      guardLabel: "Metadata",
      schema,
      query: settingsQuery,
      toValues,
      fetchFresh: () => api.getMetadataSettings(),
      save: (values, fresh) => api.updateMetadataSettings(buildBody(values, fresh)),
      invalidate: [queryKeys.metadataSettings(), queryKeys.setupStatus(), queryKeys.home()],
      onSaved: () => {
        resetChecks();
        panes.tmdb.close();
        panes.musicbrainz.close();
        onSaved?.();
      },
    },
    onSavingChange,
  );
  const { form } = metadataForm;
  // A stored region the form rejects (none chosen yet) opens TMDB during render, so
  // its error is never hidden behind a closed row while another source is saved.
  if (form.formState.errors.tmdbRegion !== undefined && !panes.tmdb.open) {
    panes.tmdb.openPane();
  }
  const handleTest = (source: Source, stored: MetadataSettingsView) => {
    const body = sourceBody(source, buildBody(form.getValues(), stored));
    return checks[source].test(async () =>
      nothingToProbe({ source, body, stored }) ? null : checkSource(body),
    );
  };
  const handleDiscard = () => {
    metadataForm.discard();
    resetChecks();
  };
  const testLine = (source: Source, stored: MetadataSettingsView) => (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
      <Button
        type="button"
        variant="outline"
        className={`${DESKTOP_ROW_ACTION} max-lg:h-11`}
        disabled={checks[source].testing}
        aria-label={`Test ${SOURCE_NAMES[source]}`}
        // handleTest never rejects: a failed probe is the verdict it shows.
        onClick={() => void handleTest(source, stored)}
      >
        {checks[source].testing ? "Testing…" : "Test"}
      </Button>
      <StatusChip
        status={connectionChip(checks[source].check, "source")}
        variant="line"
        className="text-small"
      />
    </div>
  );
  const sourceRow = (
    source: Source,
    stored: MetadataSettingsView,
    { icon, facts, phoneFacts, fields }: SourceFacts,
  ) => (
    <EditPaneRow
      icon={icon}
      title={SOURCE_NAMES[source]}
      chip={connectionChip(checks[source].check, "source")}
      facts={facts}
      phoneFacts={phoneFacts}
      reason={checkReason(checks[source].check)}
      pane={panes[source]}
      isDirty={metadataForm.isDirty}
      onDiscard={handleDiscard}
    >
      {fields}
      {testLine(source, stored)}
    </EditPaneRow>
  );

  return (
    <SettingsGroup
      anchor="metadata"
      title="Metadata"
      {...(layout === "desktop"
        ? { description: "Where titles, dates and artwork come from." }
        : {})}
      drawn
    >
      <SettingsLoad
        query={settingsQuery}
        isReady={metadataForm.isReady}
        loading={<Skeleton aria-hidden className="h-32 w-full rounded-lg" />}
        fallback="Couldn't load the metadata settings."
      >
        {(loaded) => (
          // handleSubmit never rejects; a failed save lands in metadataForm.saveError, which the bar shows.
          <form
            onSubmit={(event) => void metadataForm.handleSubmit(event)}
            className="flex flex-col gap-3"
          >
            <div className={SETTINGS_CARD}>
              {sourceRow("tmdb", loaded, {
                icon: Film,
                facts: tmdbFacts(loaded),
                phoneFacts: "Movies and series",
                fields: <TmdbFields form={form} hasSecret={loaded.has_tmdb_api_key} />,
              })}
              {sourceRow("musicbrainz", loaded, {
                icon: Disc3,
                facts: "Music",
                phoneFacts: "Music",
                fields: <MusicBrainzFields form={form} />,
              })}
            </div>
            <RestartSaveBar form={metadataForm} onDiscard={handleDiscard} />
          </form>
        )}
      </SettingsLoad>
    </SettingsGroup>
  );
}

function tmdbFacts(settings: MetadataSettingsView): string {
  const key = settings.has_tmdb_api_key ? "key saved" : "no key";
  return `Movies and series · ${key} · region ${regionName(settings.tmdb_region)}`;
}
