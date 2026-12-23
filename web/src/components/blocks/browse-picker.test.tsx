import { describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { BrowsePicker } from "@/components/blocks/browse-picker";
import { server } from "@/test/server";
import { apiError } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { AT_REST_AND_HOVERED, classesOf, expectText, surfaceOf } from "@/test/contrast";

// What the server lists under each path: `""` is the folders cider sees.
type Disk = Readonly<Record<string, readonly string[]>>;

const TWO_ROOTS: Disk = {
  "": ["/library/tv", "/music"],
  "/library/tv": ["/library/tv/Andor (2022)"],
  "/library/tv/Andor (2022)": [],
  "/music": [],
};

// As the server does, a folder outside the listed ones is refused.
function serve(disk: Disk) {
  server.use(
    http.get("/api/fs/browse", ({ request }) => {
      const folders = disk[new URL(request.url).searchParams.get("path") ?? ""];
      return folders === undefined
        ? apiError(403, "forbidden", "forbidden")
        : HttpResponse.json(
            folders.map((path) => ({ name: path.slice(path.lastIndexOf("/") + 1), path })),
          );
    }),
  );
}

function pick(openAt?: string) {
  const onSelect = vi.fn();
  renderWithProviders(
    <BrowsePicker
      open
      onOpenChange={() => {}}
      onSelect={onSelect}
      {...(openAt === undefined ? {} : { openAt })}
    />,
  );
  return { onSelect, user: userEvent.setup() };
}

const useButton = () => screen.getByRole("button", { name: "Use this folder" });
const upButton = () => screen.queryByRole("button", { name: "Up one folder" });

describe("BrowsePicker", () => {
  it("opens at the folders cider sees, where none is chosen yet", async () => {
    serve(TWO_ROOTS);
    pick();

    expect(await screen.findByRole("button", { name: "tv" })).toBeInTheDocument();
    expect(
      within(screen.getByRole("list", { name: "Folders" }))
        .getAllByRole("button")
        .map((row) => row.textContent),
    ).toEqual(["tv", "music"]);
    expect(screen.getByRole("dialog", { name: "Choose a folder" })).toHaveTextContent(
      "Folders cider sees",
    );
    expect(useButton()).toBeDisabled();
    expect(upButton()).toBeNull();
  });

  it("opens a folder with one tap, and takes the folder that is open", async () => {
    serve(TWO_ROOTS);
    const { user, onSelect } = pick();

    await user.click(await screen.findByRole("button", { name: "tv" }));
    await user.click(await screen.findByRole("button", { name: "Andor (2022)" }));
    expect(await screen.findByText("No folders in here.")).toBeInTheDocument();
    expect(screen.getByText("/library/tv/Andor (2022)")).toBeInTheDocument();
    await user.click(useButton());

    expect(onSelect).toHaveBeenCalledExactlyOnceWith("/library/tv/Andor (2022)");
  });

  it("goes up to the parent folder, and from a listed folder back to the list", async () => {
    serve(TWO_ROOTS);
    const { user } = pick("/library/tv/Andor (2022)");

    await user.click(await screen.findByRole("button", { name: "Up one folder" }));
    expect(await screen.findByRole("button", { name: "Andor (2022)" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Up one folder" }));

    expect(await screen.findByRole("button", { name: "music" })).toBeInTheDocument();
    expect(upButton()).toBeNull();
  });

  it("opens inside the one folder cider sees, whose list stays one step up", async () => {
    serve({ "": ["/media"], "/media": ["/media/movies"] });
    const { user } = pick();

    expect(await screen.findByRole("button", { name: "movies" })).toBeInTheDocument();
    expect(screen.getByText("/media")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Up one folder" }));

    expect(await screen.findByRole("button", { name: "media" })).toBeInTheDocument();
    expect(screen.getByText("Folders cider sees")).toBeInTheDocument();
  });

  it("shows a retry path when the listing fails", async () => {
    serve({ "": ["/library/tv", "/music"] });
    pick("/library/tv");

    expect(await screen.findByRole("alert")).toHaveTextContent("forbidden");
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("says why a folder does not open, and keeps the way back", async () => {
    server.use(
      http.get("/api/fs/browse", ({ request }) =>
        new URL(request.url).searchParams.get("path") === "/lost+found"
          ? apiError(400, "bad_request", "cider has no access to this folder.")
          : HttpResponse.json([
              { name: "lost+found", path: "/lost+found" },
              { name: "media", path: "/media" },
            ]),
      ),
    );
    const { user } = pick();

    await user.click(await screen.findByRole("button", { name: "lost+found" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "cider has no access to this folder.",
    );
    await user.click(screen.getByRole("button", { name: "Up one folder" }));

    expect(await screen.findByRole("button", { name: "media" })).toBeInTheDocument();
  });
});

describe("BrowsePicker palette A contrast", () => {
  it("keeps the way up at AA at rest and hovered", async () => {
    serve(TWO_ROOTS);
    pick("/library/tv");

    const up = await screen.findByRole("button", { name: "Up one folder" });
    for (const [state, variants] of AT_REST_AND_HOVERED) {
      expectText(`up row ${state}`, classesOf(up), surfaceOf(up), { variants });
    }
  });
});
