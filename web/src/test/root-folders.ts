import { http, HttpResponse } from "msw";

import type { RootFolderView } from "@/lib/api";
import { EMPTY_ROOT_FOLDER } from "@/test/fixtures";
import { server } from "@/test/server";

export const MOVIE_ROOT: RootFolderView = {
  ...EMPTY_ROOT_FOLDER,
  created_at: 1700000000,
  id: 1,
  media_type: "movies",
  path: "/mnt/media/movies",
};

// When the mockup's hard-link checks ran.
export const NOW = new Date(2026, 10, 13, 18, 0);

export function serveRoots(roots: RootFolderView[]) {
  server.use(http.get("/api/root-folders", () => HttpResponse.json(roots)));
}

// The folders the picker lists under each path; `""` holds the ones cider sees.
export function serveFolders(folders: Readonly<Record<string, readonly string[]>> = { "": [] }) {
  server.use(
    http.get("/api/fs/browse", ({ request }) =>
      HttpResponse.json(
        (folders[new URL(request.url).searchParams.get("path") ?? ""] ?? []).map((path) => ({
          name: path.slice(path.lastIndexOf("/") + 1),
          path,
        })),
      ),
    ),
  );
}
