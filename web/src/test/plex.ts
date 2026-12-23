import { http, HttpResponse } from "msw";
import { screen } from "@testing-library/react";

import type { PlexLinkView } from "@/lib/plexLink";
import { apiError } from "@/test/fixtures";
import { server } from "@/test/server";

export const PLEX_LISTING = {
  kind: "listed",
  web_url: "https://app.plex.tv/desktop/#!/server/abc/details?key=%2Flibrary%2Fmetadata%2F7",
  app_url: "plex://preplay/?metadataKey=%2Flibrary%2Fmetadata%2F7&server=abc",
} as const satisfies PlexLinkView;

/**
 * Answers where the title at `path` (`/api/movies/1`) opens in Plex with each of `answers` in
 * turn, a number a failure of that status, then with the last one for good.
 */
export function servePlexLink(path: string, ...answers: (PlexLinkView | number)[]) {
  const seen = { asked: 0 };
  server.use(
    http.get(`${path}/plex-link`, () => {
      const answer = answers[Math.min(seen.asked, answers.length - 1)];
      seen.asked += 1;
      return typeof answer === "number"
        ? apiError(answer, "upstream", "upstream service error")
        : HttpResponse.json(answer);
    }),
  );
  return seen;
}

/** What a title page's header offers, buttons and links alike, by name and in order. */
export function headerActions(): string[] {
  const row = screen.getByRole("banner").querySelectorAll("[data-variant]");
  return [...row].map((action) => action.getAttribute("aria-label") ?? action.textContent ?? "");
}
