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

/** A form's answers: one is required for each question asked. */
export function answersSchema(questions: readonly Question[]) {
  const id = (question: Question) => (questions.includes(question) ? CHOSEN : z.string());
  return z.object({
    rootFolder: id("rootFolder"),
    qualityProfile: id("qualityProfile"),
    seasons: z.enum(SEASON_CHOICES.map((choice) => choice.value)),
    albumTypes: id("albumTypes"),
  });
}

/** An add's folder and profiles by id, and its seasons. */
export type AddAnswers = z.infer<ReturnType<typeof answersSchema>>;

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
