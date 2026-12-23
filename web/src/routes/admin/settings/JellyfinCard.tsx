import { useQuery } from "@tanstack/react-query";
import type { UseFormReturn } from "react-hook-form";
import { z } from "zod";
import { Tv } from "lucide-react";

import { api } from "@/lib/api";
import type { JellyfinSettingsView, UpdateJellyfinSettingsRequest } from "@/lib/api";
import { applySecret } from "@/lib/secret";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { connectionChip } from "@/lib/status/connections";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { EditPaneRow, RowSection } from "@/components/blocks/edit-pane";
import { useEditPane } from "@/components/blocks/edit-pane-state";
import { HomeNetworkAsk } from "@/components/blocks/home-network-ask";
import { ClearableSecretField } from "@/components/blocks/secret-field";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { runProbe } from "@/lib/normalizeProbe";
import {
  checkAsksForHome,
  rowReason,
  saveOrAsk,
  serverHost,
  standingError,
  useConnectionCheck,
  type ServerProbed,
} from "@/routes/admin/settings/connection-check";
import { RestartSaveBar, SettingsLoad } from "@/routes/admin/settings/restart-form";
import { useRestartSettingsForm } from "@/routes/admin/settings/useRestartSettingsForm";

const schema = z.object({
  url: z.string(),
  apiKey: z.string(),
  clearApiKey: z.boolean(),
});

type FormValues = z.infer<typeof schema>;

function toValues(settings: JellyfinSettingsView): FormValues {
  return { url: settings.url ?? "", apiKey: "", clearApiKey: false };
}

function buildBody(values: FormValues): UpdateJellyfinSettingsRequest {
  const url = values.url.trim();
  let body: UpdateJellyfinSettingsRequest = { url: url === "" ? null : url };
  body = applySecret(body, "api_key", values.apiKey);
  if (values.clearApiKey) body = { ...body, api_key: null };
  return body;
}

async function checkJellyfin(body: UpdateJellyfinSettingsRequest): Promise<ServerProbed> {
  return { result: await runProbe(() => api.testJellyfinSettings(body)), url: body.url ?? "" };
}

export interface JellyfinCardProps {
  /** Called with `true` when a save starts and `false` when it settles, whatever the outcome. */
  onSavingChange?: (saving: boolean) => void;
  /** The unsaved-changes guard id; the settings page's `plex.jellyfin-server` by default. */
  guardId?: GuardId;
}

function ApiKeyField({ form, hasApiKey }: { form: UseFormReturn<FormValues>; hasApiKey: boolean }) {
  return (
    <ClearableSecretField
      control={form.control}
      name="apiKey"
      clearName="clearApiKey"
      label="Jellyfin API key"
      clearLabel="Remove the saved key"
      clearAriaLabel="Clear Jellyfin API key"
      hasSecret={hasApiKey}
      onClear={() => form.setValue("apiKey", "")}
    >
      <p className="text-small text-muted-foreground">
        Create a key in Jellyfin under Dashboard, API Keys. After each import cider refreshes every
        Jellyfin library of that type.
      </p>
    </ClearableSecretField>
  );
}

/**
 * The Jellyfin row: its status, and Connect (Edit once set up) opening the
 * server and API key in place under it. With `anchored` the row is the
 * `jellyfin-server` section, as on Settings › Media servers. Saving restarts
 * cider, and the pane closes once it is back.
 */
export function JellyfinRow({
  onSavingChange,
  guardId = "plex.jellyfin-server",
  anchored = false,
}: JellyfinCardProps & { anchored?: boolean }) {
  const pane = useEditPane("jellyfin-server");
  const settingsQuery = useQuery(queries.jellyfinSettings());
  const settings = settingsQuery.data;
  const saved = settings?.url && settings.has_api_key ? { url: settings.url } : null;
  const connection = useConnectionCheck({
    target: "jellyfin",
    saved,
    probe: checkJellyfin,
  });
  const jellyfinForm = useRestartSettingsForm(
    {
      guardId,
      guardLabel: "Jellyfin",
      schema,
      query: settingsQuery,
      toValues,
      fetchFresh: () => api.getJellyfinSettings(),
      save: (values) =>
        saveOrAsk(
          () => api.updateJellyfinSettings(buildBody(values)),
          (result) => connection.saveRefused({ result, url: values.url }),
        ),
      invalidate: [queryKeys.jellyfinSettings()],
      onSaved: () => {
        connection.reset();
        pane.close();
      },
    },
    onSavingChange,
  );
  const { form } = jellyfinForm;
  const handleDiscard = () => {
    jellyfinForm.discard();
    connection.reset();
  };
  const handleTest = () => {
    // test never rejects: a failed probe is the verdict it shows.
    void connection.test(() => checkJellyfin(buildBody(form.getValues())));
  };
  const handleAllowed = () =>
    connection.runAgain({
      // handleSubmit never rejects; a failed save lands in jellyfinForm.saveError, which the bar shows.
      save: () => void jellyfinForm.handleSubmit(),
      retest: handleTest,
    });

  const host = saved === null ? null : serverHost(saved.url);
  const chip = connectionChip(connection.check, "server");
  const content = (
    <SettingsLoad
      query={settingsQuery}
      isReady={jellyfinForm.isReady}
      loading={<Skeleton aria-hidden className="h-16 w-full rounded-none" />}
      fallback="Couldn't load the Jellyfin settings."
    >
      {(loaded) => (
        // handleSubmit never rejects; a failed save lands in jellyfinForm.saveError, which the bar shows.
        <form onSubmit={(event) => void jellyfinForm.handleSubmit(event)}>
          <EditPaneRow
            icon={Tv}
            title="Jellyfin"
            chip={chip}
            {...(host === null
              ? {}
              : {
                  facts: <span className="font-mono">{host.withPort}</span>,
                  phoneFacts: host.name,
                })}
            reason={rowReason(connection.check, pane)}
            editLabel={saved === null ? "Connect" : "Edit"}
            pane={pane}
            isDirty={jellyfinForm.isDirty}
            onDiscard={handleDiscard}
          >
            <div className="flex flex-col gap-1.5">
              <Label htmlFor="jellyfin-url">Server</Label>
              <Input
                id="jellyfin-url"
                placeholder="http://192.0.2.10:8096"
                className="lg:max-w-105"
                {...form.register("url")}
              />
            </div>
            <ApiKeyField form={form} hasApiKey={loaded.has_api_key} />
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <Button
                type="button"
                variant="outline"
                className={`${DESKTOP_ROW_ACTION} max-lg:h-11`}
                disabled={connection.testing}
                onClick={handleTest}
              >
                {connection.testing ? "Testing…" : "Test"}
              </Button>
              <StatusChip status={chip} variant="line" className="text-small" />
            </div>
            {connection.latest && checkAsksForHome(connection.check) ? (
              <HomeNetworkAsk url={connection.latest.url} onAllowed={handleAllowed} />
            ) : null}
            <RestartSaveBar
              form={{
                ...jellyfinForm,
                saveError: standingError(jellyfinForm.saveError, connection.check),
              }}
              onDiscard={handleDiscard}
            />
          </EditPaneRow>
        </form>
      )}
    </SettingsLoad>
  );
  return anchored ? (
    <RowSection anchor="jellyfin-server" title="Jellyfin">
      {content}
    </RowSection>
  ) : (
    content
  );
}

/** Jellyfin as the setup wizard shows it: its row under its own heading. */
export function JellyfinCard(props: JellyfinCardProps) {
  return (
    <SettingsGroup anchor="jellyfin-server" title="Jellyfin" drawn>
      <div className={SETTINGS_CARD}>
        <JellyfinRow {...props} />
      </div>
    </SettingsGroup>
  );
}
