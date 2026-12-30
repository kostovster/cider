import { Controller, useFormState, useWatch } from "react-hook-form";

import { HomeNetworkAsk } from "@/components/blocks/home-network-ask";
import { ClearableSecretField } from "@/components/blocks/secret-field";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import type { SubtitleSample, SubtitlesView } from "@/lib/api";
import { connectionChip, type ConnectionCheck } from "@/lib/status/connections";
import type { ChipStatus } from "@/lib/status/chip";
import { checkAsksForHome } from "@/routes/admin/settings/connection-check";
import { CheckReason } from "@/routes/admin/settings/connection-rows";
import {
  LANGUAGE_NAMES,
  SUBTITLE_LANGUAGES,
  lackingWords,
  planWords,
} from "@/routes/admin/settings/subtitles/subtitle-words";
import type {
  FormValues,
  SubtitlesControl,
  SubtitlesEdit,
} from "@/routes/admin/settings/subtitles/useSubtitlesForm";

/** The chip of what is known of the models; `undefined` while nothing is. */
export function modelsChip(check: ConnectionCheck): ChipStatus | undefined {
  return check.state === "unset" ? undefined : connectionChip(check, "server");
}

function FieldError({ control, name }: { control: SubtitlesControl; name: keyof FormValues }) {
  const message = useFormState({ control, name }).errors[name]?.message;
  return message === undefined ? null : (
    <p role="alert" className="text-small text-status-failed">
      {message}
    </p>
  );
}

/** Make subtitles, on or off; `onTurnedOn` runs once it stands on in the form. */
export function MakeSwitch({
  control,
  onTurnedOn,
}: {
  control: SubtitlesControl;
  onTurnedOn: () => void;
}) {
  return (
    <label
      htmlFor="subtitles-on"
      className="flex items-start justify-between gap-4 px-4 py-2.5 lg:py-3"
    >
      <span className="flex min-w-0 flex-col gap-1">
        <span id="subtitles-on-label" className="text-body font-medium">
          Make subtitles
        </span>
        <span id="subtitles-on-help" className="text-small text-muted-foreground">
          Writes missing subtitles beside your movies and episodes. Subtitles you already have stay
          as they are.
        </span>
      </span>
      <span className="flex min-h-11 shrink-0 items-center lg:min-h-6">
        <Controller
          control={control}
          name="on"
          render={({ field }) => (
            <Switch
              id="subtitles-on"
              checked={field.value}
              onCheckedChange={(on) => {
                field.onChange(on);
                if (on) onTurnedOn();
              }}
              aria-labelledby="subtitles-on-label"
              aria-describedby="subtitles-on-help"
            />
          )}
        />
      </span>
    </label>
  );
}

function LanguageTicks({
  control,
  work,
  phone,
}: {
  control: SubtitlesControl;
  work: SubtitlesView | undefined;
  phone: boolean;
}) {
  return (
    <Controller
      control={control}
      name="languages"
      render={({ field }) => (
        <div className={phone ? SETTINGS_CARD : "grid grid-cols-4 gap-x-4"}>
          {SUBTITLE_LANGUAGES.map((language, index) => {
            const lackingId = `subtitles-lacking-${language}`;
            return (
              <label
                key={language}
                className={
                  phone
                    ? "flex min-h-14 flex-row-reverse items-center justify-between gap-3 px-4 py-2"
                    : "flex min-h-11 items-start gap-2"
                }
              >
                <Checkbox
                  // The first tick takes the focus when a save is refused for want of one.
                  ref={index === 0 ? field.ref : undefined}
                  checked={field.value.includes(language)}
                  onCheckedChange={(next) =>
                    field.onChange(
                      SUBTITLE_LANGUAGES.filter((other) =>
                        other === language ? next === true : field.value.includes(other),
                      ),
                    )
                  }
                  aria-label={LANGUAGE_NAMES[language]}
                  aria-describedby={lackingId}
                />
                <span className="min-w-0">
                  <span className="block text-body-m lg:text-body">{LANGUAGE_NAMES[language]}</span>
                  <span id={lackingId} className="block text-small text-muted-foreground">
                    {work === undefined ? null : lackingWords(work, language)}
                  </span>
                </span>
              </label>
            );
          })}
        </div>
      )}
    />
  );
}

function PlanLine({
  control,
  work,
}: {
  control: SubtitlesControl;
  work: SubtitlesView | undefined;
}) {
  const [languages, listening] = useWatch({ control, name: ["languages", "listening"] });
  const plan = work === undefined ? null : planWords(work, languages, listening.trim() !== "");
  return (
    <p aria-live="polite" className="text-small text-muted-foreground empty:sr-only">
      {plan === null ? null : (
        <>
          <span className="font-medium text-foreground">{plan.lead}</span> {plan.rest}
        </>
      )}
    </p>
  );
}

/** The four languages, each with how many titles lack it, over what the ticked ones would take. */
export function LanguageFields({
  control,
  work,
  phone,
}: {
  control: SubtitlesControl;
  work: SubtitlesView | undefined;
  phone: boolean;
}) {
  return (
    <>
      <LanguageTicks control={control} work={work} phone={phone} />
      <FieldError control={control} name="languages" />
      <PlanLine control={control} work={work} />
    </>
  );
}

function Sentences({ sentences }: { sentences: readonly SubtitleSample[] }) {
  return (
    <div className="text-small">
      <p className="text-muted-foreground">“Did you miss me?” in each language:</p>
      <ul className="mt-1 flex flex-col gap-1">
        {sentences.map(({ language, text }) => (
          <li key={language}>
            <span className="text-muted-foreground">{LANGUAGE_NAMES[language]} · </span>
            <span lang={language}>{text}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function TestLine({ edit, phone }: { edit: SubtitlesEdit; phone: boolean }) {
  const { check, tested, testing } = edit;
  const chip = modelsChip(check);
  const asksForHome = checkAsksForHome(check);
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <Button
          type="button"
          variant="outline"
          className={`${DESKTOP_ROW_ACTION} max-lg:h-11`}
          disabled={testing}
          onClick={edit.test}
        >
          {testing ? "Testing…" : "Test"}
        </Button>
        {chip === undefined ? null : (
          <StatusChip status={chip} variant="line" className="text-small" />
        )}
      </div>
      {phone && !asksForHome ? <CheckReason check={check} kind="server" /> : null}
      {tested !== undefined && asksForHome ? (
        <HomeNetworkAsk url={tested.url} onAllowed={edit.allowed} />
      ) : null}
      {tested !== undefined && tested.sentences.length > 0 ? (
        <Sentences sentences={tested.sentences} />
      ) : null}
    </div>
  );
}

/**
 * Where the models are and what they are called, with their Test; on the phone a failure's reason
 * stands here, from `lg` on the row above the pane.
 */
export function ModelFields({
  edit,
  hasKey,
  phone,
}: {
  edit: SubtitlesEdit;
  hasKey: boolean;
  phone: boolean;
}) {
  const { control, register } = edit;
  return (
    <>
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-2 lg:items-start">
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="subtitles-address">Address of the models</Label>
          <Input
            id="subtitles-address"
            placeholder="http://192.168.1.10:8086/v1"
            {...register("address")}
          />
          <FieldError control={control} name="address" />
        </div>
        <ClearableSecretField
          control={control}
          name="apiKey"
          clearName="clearApiKey"
          label="API key"
          clearLabel="Remove the saved key"
          clearAriaLabel="Clear the models' API key"
          hasSecret={hasKey}
          onClear={edit.clearTypedKey}
          labelAction={<span className="text-small text-muted-foreground">Optional</span>}
        />
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="subtitles-translating">Translating model</Label>
          <Input
            id="subtitles-translating"
            placeholder="translategemma-27b"
            {...register("translating")}
          />
          <FieldError control={control} name="translating" />
        </div>
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="subtitles-listening">Listening model</Label>
          <Input
            id="subtitles-listening"
            placeholder="whisper-large-v3"
            aria-describedby="subtitles-listening-help"
            {...register("listening")}
          />
          <p id="subtitles-listening-help" className="text-small text-muted-foreground">
            Leave empty to skip titles without English text.
          </p>
        </div>
      </div>
      <TestLine edit={edit} phone={phone} />
    </>
  );
}
