import type { SubtitleLanguageView, SubtitleSettingsView, SubtitlesView } from "@/lib/api";
import { formatCount, formatCountOf, wholePercent } from "@/lib/format";
import { unreachable } from "@/lib/utils";

/** The languages cider makes subtitles in, in the order the settings list them. */
export const SUBTITLE_LANGUAGES = [
  "en",
  "es",
  "de",
  "bg",
] as const satisfies readonly SubtitleLanguageView[];

export const LANGUAGE_NAMES = {
  en: "English",
  es: "Spanish",
  de: "German",
  bg: "Bulgarian",
} as const satisfies Record<SubtitleLanguageView, string>;

export const TOOLS_MISSING =
  "cider cannot find ffmpeg and ffprobe on this machine. Subtitles wait until both are installed.";

type Counts = SubtitlesView["languages"];
type Languages = readonly SubtitleLanguageView[];

function countsOf(counts: Counts, languages: Languages): Counts {
  return counts.filter(({ language }) => languages.includes(language));
}

/** The subtitles cider can still make in `languages`, those only its `listening` can start included. */
export function leftToMake(counts: Counts, languages: Languages, listening: boolean): number {
  return countsOf(counts, languages).reduce(
    (sum, count) => sum + count.from_text + (listening ? count.from_sound : 0),
    0,
  );
}

/** How many titles lack a language: "14 titles lack it"; empty before any title was looked at. */
export function lackingWords(view: SubtitlesView, language: SubtitleLanguageView): string {
  if (view.looked === 0 && view.videos > 0) {
    return "";
  }
  const lacking = countsOf(view.languages, [language]).reduce((sum, c) => sum + c.lacking, 0);
  return `${formatCountOf(lacking, { one: "title lacks", many: "titles lack" })} it`;
}

/** The line under the languages: its leading sentence and the rest, each empty when there is none. */
export interface PlanWords {
  readonly lead: string;
  readonly rest: string;
}

/**
 * What making `languages` would take; `null` with none chosen, while a title is in the making
 * and while the media programs are missing.
 */
export function planWords(
  view: SubtitlesView,
  languages: Languages,
  listening: boolean,
): PlanWords | null {
  if (languages.length === 0 || view.now !== null || view.tools_missing) {
    return null;
  }
  if (view.looked < view.videos) {
    return {
      lead: "",
      rest: `Reading your files, ${formatCount(view.looked)} of ${formatCount(view.videos)} so far.`,
    };
  }
  const counts = countsOf(view.languages, languages);
  if (counts.every((count) => count.lacking === 0)) {
    return { lead: "Nothing is missing.", rest: "" };
  }
  const left = leftToMake(view.languages, languages, listening);
  const textless = Math.max(...counts.map((count) => count.from_sound));
  const verb = textless === 1 ? "is" : "are";
  return {
    lead: `${formatCountOf(left, { one: "subtitle", many: "subtitles" })} to make.`,
    rest:
      textless === 0
        ? ""
        : `${formatCountOf(textless, { one: "title has", many: "titles have" })} no English text and ${verb} ${listening ? "heard first" : "skipped"}.`,
  };
}

/** How far the work is, with why it stands still: "43 made · 188 left · waits for the models". */
export function workWords(view: SubtitlesView, left: number): string {
  // Before the saved models were asked for the first time, nothing in the making only means
  // that the work is about to begin.
  const standstill =
    view.models?.state === "not_answering"
      ? " · waits for the models"
      : view.now === null && view.models !== null && view.looked === view.videos
        ? " · some are tried again later"
        : "";
  return `${formatCount(view.made)} made · ${formatCount(left)} left${standstill}`;
}

/** What is done for the title in the making, with its bar while the lines are counted. */
export interface StageWords {
  readonly word: string;
  readonly progress: { readonly fraction: number; readonly figure: string } | null;
}

export function stageWords(stage: NonNullable<SubtitlesView["now"]>["stage"]): StageWords {
  switch (stage.stage) {
    case "reading":
      return { word: "Reading its English text", progress: null };
    case "listening":
      return { word: "Listening to its sound", progress: null };
    case "translating": {
      const fraction = stage.done / stage.total;
      return {
        word: `${LANGUAGE_NAMES[stage.language]} · ${wholePercent(fraction)}%`,
        progress: {
          fraction,
          figure: `${formatCount(stage.done)} of ${formatCountOf(stage.total, { one: "line", many: "lines" })}`,
        },
      };
    }
    default:
      return unreachable(stage, `unknown subtitle stage: ${JSON.stringify(stage)}`);
  }
}

/** What the saved settings leave to make. */
export function savedLeft(saved: SubtitleSettingsView, view: SubtitlesView): number {
  return leftToMake(view.languages, saved.languages, Boolean(saved.listening_model));
}

/** The phone's one line; "On" alone while cider cannot say how much is missing, or make it. */
export function phoneWords(saved: SubtitleSettingsView, view: SubtitlesView | undefined): string {
  if (!saved.make_subtitles) {
    return "Off";
  }
  if (view === undefined || view.tools_missing) {
    return "On";
  }
  const left = savedLeft(saved, view);
  if (left > 0) {
    return `Making subtitles · ${formatCount(left)} left`;
  }
  const complete =
    view.looked === view.videos &&
    countsOf(view.languages, saved.languages).every((count) => count.lacking === 0);
  return complete ? "On · nothing is missing" : "On";
}
