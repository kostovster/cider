import { useState } from "react";
import { describe, expect, it } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { useQuery } from "@tanstack/react-query";
import { http, HttpResponse } from "msw";

import { api } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { QUALITY_PROFILE, ROOT_FOLDER, apiError, makeMovie } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { MovieEditDialog } from "@/components/blocks/movie-edit-dialog";

const FOUR_K = { ...QUALITY_PROFILE, id: 4, name: "4K", seeded: false };

// Settings › Quality's list stays mounted while the dialog closes, as it would in another tab.
function ProfilesReader() {
  useQuery({
    queryKey: queryKeys.qualityProfiles(),
    queryFn: ({ signal }) => api.listQualityProfiles(signal),
  });
  return null;
}

const MOVIE = makeMovie({ quality_profile_id: QUALITY_PROFILE.id, root_folder_id: 1 });

// Keeps the dialog mounted while it is closed, as the movie's page does.
function MoviePage() {
  const [editing, setEditing] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setEditing(true)}>
        Edit
      </button>
      <MovieEditDialog open={editing} onOpenChange={setEditing} movie={MOVIE} />
    </>
  );
}

function serveChoices() {
  server.use(
    http.get("/api/quality-profiles", () => HttpResponse.json([QUALITY_PROFILE, FOUR_K])),
    http.get("/api/root-folders", () => HttpResponse.json([ROOT_FOLDER])),
  );
}

async function chooseFourK(user: UserEvent) {
  await user.click(await screen.findByRole("combobox", { name: "Quality profile" }));
  await user.click(await screen.findByRole("option", { name: "4K" }));
}

describe("MovieEditDialog", () => {
  it("re-reads the quality profiles once a save moves the movie to another profile", async () => {
    const user = userEvent.setup();
    let profileReads = 0;
    server.use(
      http.get("/api/quality-profiles", () => {
        profileReads += 1;
        return HttpResponse.json([QUALITY_PROFILE, FOUR_K]);
      }),
      http.get("/api/root-folders", () => HttpResponse.json([ROOT_FOLDER])),
      http.patch("/api/movies/:id", () =>
        HttpResponse.json(makeMovie({ quality_profile_id: FOUR_K.id })),
      ),
    );
    const movie = makeMovie({ quality_profile_id: QUALITY_PROFILE.id, root_folder_id: 1 });
    renderWithProviders(
      <>
        <ProfilesReader />
        <MovieEditDialog open onOpenChange={() => undefined} movie={movie} />
      </>,
    );

    await user.click(await screen.findByRole("combobox", { name: "Quality profile" }));
    await user.click(await screen.findByRole("option", { name: "4K" }));
    const before = profileReads;
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(profileReads).toBeGreaterThan(before));
  });

  it("starts from the movie's own profile again after a cancelled change", async () => {
    const user = userEvent.setup();
    serveChoices();
    renderWithProviders(<MoviePage />);

    await user.click(screen.getByRole("button", { name: "Edit" }));
    await chooseFourK(user);
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Edit" }));

    expect(await screen.findByRole("combobox", { name: "Quality profile" })).toHaveTextContent(
      QUALITY_PROFILE.name,
    );
  });

  it("starts from the movie's own profile again after a refused save, without its refusal", async () => {
    const user = userEvent.setup();
    serveChoices();
    server.use(
      http.patch("/api/movies/:id", () => apiError(400, "bad_request", "Unknown root folder.")),
    );
    renderWithProviders(<MoviePage />);

    await user.click(screen.getByRole("button", { name: "Edit" }));
    await chooseFourK(user);
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Unknown root folder.");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Edit" }));

    expect(await screen.findByRole("combobox", { name: "Quality profile" })).toHaveTextContent(
      QUALITY_PROFILE.name,
    );
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});
