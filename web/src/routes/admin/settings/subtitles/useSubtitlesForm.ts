import { useQuery } from "@tanstack/react-query";
import type { Control } from "react-hook-form";
import { z } from "zod";

import type { EditPane } from "@/components/blocks/edit-pane-state";
import { useSettingsForm } from "@/hooks/useSettingsForm";
import {
  api,
  type SubtitleSample,
  type SubtitleSettingsView,
  type SubtitlesView,
  type UpdateSubtitleSettingsRequest,
} from "@/lib/api";
import { runProbe } from "@/lib/normalizeProbe";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { applySecret } from "@/lib/secret";
import { connectionChip, type ConnectionCheck } from "@/lib/status/connections";
import {
  saveOrAsk,
  standingError,
  useConnectionCheck,
  type ServerProbed,
} from "@/routes/admin/settings/connection-check";
import { SUBTITLE_LANGUAGES } from "@/routes/admin/settings/subtitles/subtitle-words";

const fields = z.object({
  on: z.boolean(),
  languages: z.array(z.enum(SUBTITLE_LANGUAGES)),
  address: z.string(),
  apiKey: z.string(),
  clearApiKey: z.boolean(),
  translating: z.string(),
  listening: z.string(),
});

export type FormValues = z.infer<typeof fields>;

const isBlank = (text: string) => text.trim() === "";

const NEEDED = [
  {
    field: "languages",
    isMissing: ({ languages }: FormValues) => languages.length === 0,
    message: "Tick at least one language.",
  },
  {
    field: "address",
    isMissing: ({ address }: FormValues) => isBlank(address),
    message: "Enter the address of the models.",
  },
  {
    field: "translating",
    isMissing: ({ translating }: FormValues) => isBlank(translating),
    message: "Enter the translating model.",
  },
] as const;

function missingToWork(values: FormValues) {
  return NEEDED.filter(({ isMissing }) => isMissing(values));
}

const schema = fields.superRefine((values, context) => {
  if (values.on) {
    for (const { field, message } of missingToWork(values)) {
      context.addIssue({ code: "custom", path: [field], message });
    }
  }
});

function toValues(settings: SubtitleSettingsView): FormValues {
  return {
    on: settings.make_subtitles,
    languages: SUBTITLE_LANGUAGES.filter((language) => settings.languages.includes(language)),
    address: settings.url ?? "",
    apiKey: "",
    clearApiKey: false,
    translating: settings.translating_model ?? "",
    listening: settings.listening_model ?? "",
  };
}

const filled = (text: string) => (isBlank(text) ? null : text.trim());

function buildBody(values: FormValues): UpdateSubtitleSettingsRequest {
  const body: UpdateSubtitleSettingsRequest = {
    make_subtitles: values.on,
    languages: values.languages,
    url: filled(values.address),
    translating_model: filled(values.translating),
    listening_model: filled(values.listening),
  };
  return values.clearApiKey
    ? { ...body, api_key: null }
    : applySecret(body, "api_key", values.apiKey);
}

interface ModelsProbed extends ServerProbed {
  // The test sentence in each language asked for; empty for a Test that did not pass.
  readonly sentences: readonly SubtitleSample[];
}

async function checkModels(body: UpdateSubtitleSettingsRequest): Promise<ModelsProbed> {
  let sentences: readonly SubtitleSample[] = [];
  const result = await runProbe(async () => {
    const answer = await api.testSubtitleSettings(body);
    sentences = answer.sentences;
    return answer;
  });
  return { result, url: body.url ?? "", sentences };
}

function servedCheck(models: SubtitlesView["models"]): ConnectionCheck {
  if (models === null) {
    return { state: "unset" };
  }
  return {
    state: "probed",
    result:
      models.state === "answering"
        ? { ok: true, message: "The models answer." }
        : { ok: false, message: models.reason },
  };
}

/**
 * The subtitle settings' one form with what cider says of the work: the Test, whose verdict
 * goes before the last answer of the saved models, and the switch, which opens `pane` when
 * something it needs is not filled in yet.
 */
export function useSubtitlesForm(pane: EditPane | null) {
  const settings = useQuery(queries.subtitleSettings());
  const work = useQuery(queries.subtitles());
  // Nothing is probed when the page opens: a visit never asks the models.
  const connection = useConnectionCheck({ target: "models", saved: null, probe: checkModels });
  const settingsForm = useSettingsForm({
    guardId: "library.subtitles",
    guardLabel: "Subtitles",
    schema,
    query: settings,
    toValues,
    fetchFresh: () => api.getSubtitleSettings(),
    save: (values) =>
      saveOrAsk(
        () => api.updateSubtitleSettings(buildBody(values)),
        (result) => {
          connection.saveRefused({ result, url: values.address, sentences: [] });
          pane?.openPane();
        },
      ),
    invalidate: [queryKeys.subtitleSettings(), queryKeys.subtitles(), queryKeys.home()],
    onSaved: () => {
      connection.reset();
      pane?.close();
    },
  });
  const check =
    connection.check.state === "unset" ? servedCheck(work.data?.models ?? null) : connection.check;
  const { form, submit } = settingsForm;
  const test = () => {
    // Fire-and-forget is safe: a failed probe is the verdict it shows.
    void connection.test(() => checkModels(buildBody(form.getValues())));
  };
  return {
    settings,
    work,
    control: form.control,
    register: form.register,
    clearTypedKey: () => form.setValue("apiKey", ""),
    isReady: settingsForm.isReady,
    isDirty: settingsForm.isDirty,
    isSaving: settingsForm.isSaving,
    saveError: standingError(settingsForm.saveError, connection.check),
    submit,
    discard: () => {
      settingsForm.discard();
      connection.reset();
    },
    turnedOn: () => {
      if (missingToWork(form.getValues()).length > 0) {
        pane?.openPane();
      }
    },
    check,
    chip: check.state === "unset" ? undefined : connectionChip(check, "server"),
    tested: connection.latest,
    testing: connection.testing,
    test,
    // Fire-and-forget is safe: submit catches every failure and shows it in the save bar.
    allowed: () => connection.runAgain({ save: () => void submit(), retest: test }),
  };
}

export type SubtitlesEdit = ReturnType<typeof useSubtitlesForm>;

export type SubtitlesControl = Control<FormValues, unknown, FormValues>;
