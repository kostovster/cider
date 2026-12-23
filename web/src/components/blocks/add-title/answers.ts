import { z } from "zod";

import { defaultAlbumTypes, type AddLists, type Question } from "@/lib/addTitle";
import type { SeasonMonitorInput } from "@/lib/api";

/** What a series add can fetch, in the order it is offered. */
export const SEASON_CHOICES = [
  { value: "LatestOnly", label: "Latest season" },
  { value: "All", label: "All seasons" },
  { value: "None", label: "None yet" },
] as const satisfies ReadonlyArray<{ value: SeasonMonitorInput; label: string }>;

const CHOSEN = z.string().min(1);

const ANSWERS = z.object({
  rootFolder: z.string(),
  qualityProfile: z.string(),
  seasons: z.enum(SEASON_CHOICES.map((choice) => choice.value)),
  albumTypes: z.string(),
});

/** An add's folder and profiles by id, and its seasons. */
export type AddAnswers = z.infer<typeof ANSWERS>;

/** A form's fields as the add's answers (`currentAnswers`); refused while one has nothing to take. */
export function answersSchema(questions: readonly Question[], lists: AddLists) {
  return ANSWERS.transform((chosen) => currentAnswers(questions, lists, chosen)).pipe(
    ANSWERS.extend({
      rootFolder: CHOSEN,
      qualityProfile: CHOSEN,
      albumTypes: questions.includes("albumTypes") ? CHOSEN : z.string(),
    }),
  );
}

function idOf(entry: { readonly id: number } | undefined): string {
  return entry === undefined ? "" : String(entry.id);
}

/** What an add takes unless it is told otherwise, empty where there is nothing to take. */
export function firstAnswers(lists: AddLists): AddAnswers {
  const { rootFolders, profiles } = lists;
  return {
    rootFolder: idOf(rootFolders.find(({ state }) => state === "ready") ?? rootFolders[0]),
    qualityProfile: idOf(profiles[0]),
    seasons: "LatestOnly",
    albumTypes: idOf(defaultAlbumTypes(lists)),
  };
}

/** What was chosen where it is asked and still listed, elsewhere what the lists hold first. */
export function currentAnswers(
  questions: readonly Question[],
  lists: AddLists,
  chosen: AddAnswers,
): AddAnswers {
  const first = firstAnswers(lists);
  const answer = (
    question: Exclude<Question, "seasons">,
    entries: readonly { readonly id: number }[],
  ) =>
    questions.includes(question) && entries.some((entry) => idOf(entry) === chosen[question])
      ? chosen[question]
      : first[question];
  return {
    rootFolder: answer("rootFolder", lists.rootFolders),
    qualityProfile: answer("qualityProfile", lists.profiles),
    seasons: chosen.seasons,
    albumTypes: answer("albumTypes", lists.metadataProfiles),
  };
}
