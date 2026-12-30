import { useQuery } from "@tanstack/react-query";
import { useWatch } from "react-hook-form";
import { Captions } from "lucide-react";
import { Navigate } from "react-router";

import { EditPaneRow } from "@/components/blocks/edit-pane";
import { useEditPane, type EditPane } from "@/components/blocks/edit-pane-state";
import { SaveBar } from "@/components/blocks/save-bar";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout } from "@/hooks/useLayout";
import type { SubtitleSettingsView } from "@/lib/api";
import { formatList } from "@/lib/format";
import { queries } from "@/lib/queries";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { PhoneGroup } from "@/routes/admin/settings/cleanup/cleanup-form";
import { rowReason, serverHost } from "@/routes/admin/settings/connection-check";
import { SettingsLoad } from "@/routes/admin/settings/restart-form";
import { LANGUAGE_NAMES, phoneWords } from "@/routes/admin/settings/subtitles/subtitle-words";
import {
  LanguageFields,
  MakeSwitch,
  ModelFields,
  modelsChip,
} from "@/routes/admin/settings/subtitles/subtitles-form";
import { WorkRows, WorkTrouble } from "@/routes/admin/settings/subtitles/subtitles-work";
import {
  useSubtitlesForm,
  type SubtitlesControl,
  type SubtitlesEdit,
} from "@/routes/admin/settings/subtitles/useSubtitlesForm";

const LIBRARY_PATH = settingsSection("library").path;

function handleSubmit(edit: SubtitlesEdit) {
  return (event: React.SubmitEvent<HTMLFormElement>) => {
    // Fire-and-forget is safe: submit catches every failure and shows it in the save bar.
    void edit.submit(event);
  };
}

function SubtitlesSaveBar({ edit }: { edit: SubtitlesEdit }) {
  return (
    <SaveBar
      isDirty={edit.isDirty}
      isSaving={edit.isSaving}
      error={edit.saveError}
      onDiscard={edit.discard}
    />
  );
}

function SwitchAndWork({
  edit,
  saved,
  on,
}: {
  edit: SubtitlesEdit;
  saved: SubtitleSettingsView;
  on: boolean;
}) {
  return (
    <>
      <MakeSwitch control={edit.control} onTurnedOn={edit.turnedOn} />
      {on ? <WorkTrouble work={edit.work} /> : null}
      <WorkRows saved={saved} work={edit.work.data} />
    </>
  );
}

function LoadedSettings({
  edit,
  children,
}: {
  edit: SubtitlesEdit;
  children: (saved: SubtitleSettingsView) => React.ReactNode;
}) {
  return (
    <SettingsLoad
      query={edit.settings}
      isReady={edit.isReady}
      loading={<Skeleton aria-hidden className="h-18 w-full rounded-none" />}
      fallback="Couldn't load the subtitle settings."
    >
      {children}
    </SettingsLoad>
  );
}

function PaneFacts({ control }: { control: SubtitlesControl }) {
  const [languages, address] = useWatch({ control, name: ["languages", "address"] });
  const names = formatList(languages.map((language) => LANGUAGE_NAMES[language]));
  const host = address.trim() === "" ? null : serverHost(address.trim()).withPort;
  return (
    <>
      {names}
      {names === "" || host === null ? null : " · "}
      {host === null ? null : <span className="font-mono">{host}</span>}
    </>
  );
}

function ModelsPane({
  edit,
  pane,
  hasKey,
}: {
  edit: SubtitlesEdit;
  pane: EditPane;
  hasKey: boolean;
}) {
  const chip = modelsChip(edit.check);
  return (
    <EditPaneRow
      icon={Captions}
      title="Languages and models"
      {...(chip === undefined ? {} : { chip })}
      facts={<PaneFacts control={edit.control} />}
      reason={rowReason(edit.check, pane)}
      pane={pane}
      isDirty={edit.isDirty}
      onDiscard={edit.discard}
    >
      <fieldset className="flex flex-col gap-2">
        <legend className="mb-2 text-body font-medium">Languages</legend>
        <LanguageFields control={edit.control} work={edit.work.data} phone={false} />
      </fieldset>
      <ModelFields edit={edit} hasKey={hasKey} phone={false} />
    </EditPaneRow>
  );
}

/**
 * Settings › Library's Subtitles from `lg`: the switch, how far the work is, and the languages
 * and models, opened in place. Switch and fields are one form, saved together.
 */
export function SubtitlesCard() {
  const pane = useEditPane("subtitles");
  const edit = useSubtitlesForm(pane);
  const on = useWatch({ control: edit.control, name: "on" });
  return (
    <SettingsGroup anchor="subtitles" title="Subtitles" drawn>
      <form className="flex flex-col gap-3" onSubmit={handleSubmit(edit)}>
        <div className={SETTINGS_CARD}>
          <LoadedSettings edit={edit}>
            {(saved) => (
              <>
                <SwitchAndWork edit={edit} saved={saved} on={on} />
                {on ? <ModelsPane edit={edit} pane={pane} hasKey={saved.has_api_key} /> : null}
              </>
            )}
          </LoadedSettings>
        </div>
        <SubtitlesSaveBar edit={edit} />
      </form>
    </SettingsGroup>
  );
}

/** Settings › Library's Subtitles below `lg`: one row pushing the page. */
export function SubtitlesSummary() {
  const saved = useQuery(queries.subtitleSettings()).data;
  const work = useQuery(queries.subtitles()).data;
  return (
    <SettingsGroup anchor="subtitles" title="Subtitles" drawn>
      <div className={SETTINGS_CARD}>
        <SettingsRow
          leading={<RowTile icon={Captions} />}
          title="Make subtitles"
          detail={saved === undefined ? null : phoneWords(saved, work)}
          to={`${LIBRARY_PATH}/subtitles`}
        />
      </div>
    </SettingsGroup>
  );
}

/** The phone's Subtitles page, pushed from Settings › Library; from `lg` the group is on Library. */
export function SubtitlesPage() {
  const layout = useLayout();
  const edit = useSubtitlesForm(null);
  const on = useWatch({ control: edit.control, name: "on" });
  if (layout === "desktop") {
    return <Navigate to={settingsHref("library", "subtitles")} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title="Subtitles" back={{ label: "Library", to: LIBRARY_PATH }} />
      <form className="flex flex-col gap-4" onSubmit={handleSubmit(edit)}>
        <div className={SETTINGS_CARD}>
          <LoadedSettings edit={edit}>
            {(saved) => <SwitchAndWork edit={edit} saved={saved} on={on} />}
          </LoadedSettings>
        </div>
        {on ? (
          <>
            <PhoneGroup label="Languages">
              <LanguageFields control={edit.control} work={edit.work.data} phone />
            </PhoneGroup>
            <PhoneGroup label="Models">
              <div className={`${SETTINGS_CARD} p-4`}>
                <div className="flex flex-col gap-4">
                  <ModelFields
                    edit={edit}
                    hasKey={edit.settings.data?.has_api_key ?? false}
                    phone
                  />
                </div>
              </div>
            </PhoneGroup>
          </>
        ) : null}
        <SubtitlesSaveBar edit={edit} />
      </form>
    </div>
  );
}
