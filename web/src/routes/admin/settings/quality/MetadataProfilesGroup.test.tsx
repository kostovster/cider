import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within, type BoundFunctions, type queries } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { MetadataProfileRequest, MetadataProfileView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { MetadataProfilesGroup } from "@/routes/admin/settings/quality/MetadataProfilesGroup";
import { apiError } from "@/test/fixtures";

const STANDARD: MetadataProfileView = {
  allowed_release_types: ["Album", "Ep", "Live", "Soundtrack"],
  created_at: "2024-01-01T00:00:00Z",
  id: 1,
  is_default: false,
  kind: "Standard",
  name: "Standard",
  seeded: true,
};

const NONE: MetadataProfileView = {
  allowed_release_types: [],
  created_at: "2024-01-01T00:00:00Z",
  id: 2,
  is_default: false,
  kind: "None",
  name: "None",
  seeded: true,
};

const SINGLES: MetadataProfileView = {
  allowed_release_types: ["Single", "Ep"],
  created_at: "2024-02-01T00:00:00Z",
  id: 4,
  is_default: false,
  kind: "Standard",
  name: "Singles only",
  seeded: false,
};

function profiles(list: MetadataProfileView[]): void {
  server.use(http.get("/api/metadata-profiles", () => HttpResponse.json(list)));
}

function renderGroup() {
  return renderWithProviders(
    <>
      <MetadataProfilesGroup />
      <Toaster />
    </>,
  );
}

async function openMenu(user: UserEvent, name: string): Promise<void> {
  await user.click(await screen.findByRole("button", { name: `More for ${name}` }));
}

async function editDialog(user: UserEvent, name: string) {
  await user.click(await screen.findByRole("button", { name: `Edit ${name}` }));
  return within(await screen.findByRole("dialog"));
}

type DialogQueries = BoundFunctions<typeof queries>;

function pressedTypes(dialog: DialogQueries): string[] {
  return dialog.queryAllByRole("button", { pressed: true }).map((chip) => chip.textContent ?? "");
}

async function chooseKind(user: UserEvent, dialog: DialogQueries, kind: string): Promise<void> {
  await user.click(dialog.getByRole("combobox", { name: "Kind" }));
  await user.click(await screen.findByRole("option", { name: kind }));
}

describe("MetadataProfilesGroup", () => {
  beforeEach(() => {
    stubDesktop();
  });

  it("is Album types: each profile's release types and Edit, the default tagged", async () => {
    profiles([{ ...STANDARD, is_default: true }, NONE, SINGLES]);
    renderGroup();

    const group = await screen.findByRole("region", { name: "Album types 3" });
    expect(group).toHaveAttribute("id", "metadata-profiles");
    expect(
      within(group).getByText("Which releases cider follows for an artist."),
    ).toBeInTheDocument();
    expect(
      (await screen.findAllByRole("button", { name: /^Edit / })).map((edit) =>
        edit.getAttribute("aria-label"),
      ),
    ).toEqual(["Edit Standard", "Edit None", "Edit Singles only"]);
    expect(screen.getByText("Default")).toBeInTheDocument();
    expect(screen.getByText("Albums, EPs, Live, Soundtrack")).toBeInTheDocument();
    // Listed in release-type order, whatever order the server stored them in.
    expect(screen.getByText("EPs, Singles")).toBeInTheDocument();
    expect(screen.getByText("Monitors no new releases")).toBeInTheDocument();
    const add = screen.getByRole("button", { name: "Add album type" });
    expect(add).toHaveTextContent("Add");
    expect(add).toHaveAttribute("data-variant", "outline");
  });

  it("offers Delete only on a profile cider did not seed", async () => {
    const user = userEvent.setup();
    profiles([STANDARD, SINGLES]);
    renderGroup();
    await screen.findByRole("button", { name: "Edit Standard" });

    expect(screen.queryByRole("button", { name: "More for Standard" })).toBeNull();
    await openMenu(user, "Singles only");
    expect(await screen.findByRole("menuitem", { name: "Delete" })).not.toHaveAttribute(
      "aria-disabled",
    );
  });

  it("edits a seeded profile's name and release types but not its kind, sending the whole profile", async () => {
    const user = userEvent.setup();
    let body: MetadataProfileRequest | null = null;
    profiles([STANDARD]);
    server.use(
      http.patch("/api/metadata-profiles/1", async ({ request }) => {
        body = (await request.json()) as MetadataProfileRequest;
        return HttpResponse.json({ ...STANDARD, ...body });
      }),
    );
    renderGroup();

    const dialog = await editDialog(user, "Standard");
    const kind = dialog.getByRole("combobox", { name: "Kind" });
    expect(kind).toBeDisabled();
    expect(kind).toHaveAccessibleDescription(/A seeded profile keeps its kind\./);

    const live = dialog.getByRole("button", { name: "Live" });
    expect(live).toHaveAttribute("aria-pressed", "true");
    expect(live.querySelector("svg.lucide-check")).not.toBeNull();
    await user.click(live);
    expect(live).toHaveAttribute("aria-pressed", "false");
    expect(live.querySelector("svg.lucide-check")).toBeNull();

    const name = dialog.getByLabelText("Name");
    await user.clear(name);
    await user.type(name, " Everything but live ");
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Metadata profile saved")).toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(body).toEqual({
      name: "Everything but live",
      kind: "Standard",
      allowed_release_types: ["Album", "Ep", "Soundtrack"],
    });
  });

  it("changes a custom profile's kind without resetting its release types", async () => {
    const user = userEvent.setup();
    let body: MetadataProfileRequest | null = null;
    profiles([SINGLES]);
    server.use(
      http.patch("/api/metadata-profiles/4", async ({ request }) => {
        body = (await request.json()) as MetadataProfileRequest;
        return HttpResponse.json({ ...SINGLES, ...body });
      }),
    );
    renderGroup();

    const dialog = await editDialog(user, "Singles only");
    expect(dialog.queryByText(/A seeded profile keeps its kind\./)).toBeNull();
    await chooseKind(user, dialog, "Compilations");
    expect(pressedTypes(dialog)).toEqual(["EPs", "Singles"]);
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Metadata profile saved")).toBeInTheDocument();
    expect(body).toEqual({
      name: "Singles only",
      kind: "Compilations",
      allowed_release_types: ["Ep", "Single"],
    });
  });

  it("creates a profile, prefilling the release types from the chosen kind", async () => {
    const user = userEvent.setup();
    let body: MetadataProfileRequest | null = null;
    let release = () => {};
    profiles([STANDARD]);
    server.use(
      http.post("/api/metadata-profiles", async ({ request }) => {
        body = (await request.json()) as MetadataProfileRequest;
        await new Promise<void>((resolve) => {
          release = resolve;
        });
        return HttpResponse.json({ ...SINGLES, ...body, id: 9 }, { status: 201 });
      }),
    );
    renderGroup();
    await screen.findByText("Standard");

    await user.click(screen.getByRole("button", { name: "Add album type" }));
    const dialog = within(await screen.findByRole("dialog", { name: "Add metadata profile" }));
    // Each kind starts from the set cider seeds for it.
    expect(pressedTypes(dialog)).toEqual(["Albums", "EPs", "Live", "Soundtrack"]);
    await chooseKind(user, dialog, "Compilations");
    expect(pressedTypes(dialog)).toEqual(["Albums", "EPs", "Compilations", "Live", "Soundtrack"]);
    await chooseKind(user, dialog, "None");
    expect(pressedTypes(dialog)).toEqual([]);

    await user.type(dialog.getByLabelText("Name"), "Albums only");
    await user.click(dialog.getByRole("button", { name: "Albums" }));
    await user.click(dialog.getByRole("button", { name: "Create profile" }));
    expect(await dialog.findByRole("button", { name: "Creating…" })).toBeDisabled();
    release();

    expect(await screen.findByText("Metadata profile created")).toBeInTheDocument();
    expect(body).toEqual({
      name: "Albums only",
      kind: "None",
      allowed_release_types: ["Album"],
    });
  });

  it("requires a name", async () => {
    const user = userEvent.setup();
    profiles([STANDARD]);
    renderGroup();
    await screen.findByText("Standard");

    await user.click(screen.getByRole("button", { name: "Add album type" }));
    const dialog = within(await screen.findByRole("dialog"));
    await user.click(dialog.getByRole("button", { name: "Create profile" }));

    expect(await dialog.findByText("Required")).toBeInTheDocument();
    expect(dialog.getByLabelText("Name")).toHaveAccessibleDescription("Required");
  });

  it("asks before Esc or Cancel discards a dirty dialog, and closes a clean one at once", async () => {
    const user = userEvent.setup();
    profiles([SINGLES]);
    renderGroup();

    await editDialog(user, "Singles only");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByText("Discard changes?")).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Edit Singles only" })).toHaveFocus(),
    );

    const dialog = await editDialog(user, "Singles only");
    await user.click(dialog.getByRole("button", { name: "Albums" }));
    await user.keyboard("{Escape}");
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(dialog.getByRole("button", { name: "Albums" })).toHaveAttribute("aria-pressed", "true");

    await user.click(dialog.getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("shows a failed save inside the dialog and keeps it open", async () => {
    const user = userEvent.setup();
    profiles([SINGLES]);
    server.use(
      http.patch("/api/metadata-profiles/4", () =>
        apiError(422, "unprocessable", 'unknown release type "Bootleg"'),
      ),
    );
    renderGroup();

    const dialog = await editDialog(user, "Singles only");
    await user.click(dialog.getByRole("button", { name: "Albums" }));
    await user.click(dialog.getByRole("button", { name: "Save changes" }));

    expect(await dialog.findByRole("alert")).toHaveTextContent('unknown release type "Bootleg"');
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("deletes a custom profile only after the confirm, then focuses Add profile", async () => {
    const user = userEvent.setup();
    let list = [STANDARD, SINGLES];
    const deletes: string[] = [];
    server.use(
      http.get("/api/metadata-profiles", () => HttpResponse.json(list)),
      http.delete("/api/metadata-profiles/:id", ({ params }) => {
        deletes.push(String(params.id));
        list = [STANDARD];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderGroup();

    await openMenu(user, "Singles only");
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog", { name: "Delete “Singles only”?" }));
    expect(deletes).toEqual([]);
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    expect(await screen.findByText("Metadata profile deleted")).toBeInTheDocument();
    expect(deletes).toEqual(["4"]);
    await waitFor(() => expect(screen.queryByText("Singles only")).not.toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Add album type" })).toHaveFocus();
  });

  it("shows the in-use 409 inside the delete confirm as the server wrote it", async () => {
    const user = userEvent.setup();
    profiles([SINGLES]);
    server.use(
      http.delete("/api/metadata-profiles/4", () =>
        apiError(
          409,
          "conflict",
          "metadata profile 4 is in use by one or more artists and cannot be deleted",
        ),
      ),
    );
    renderGroup();

    await openMenu(user, "Singles only");
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog"));
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    expect(await confirm.findByRole("alert")).toHaveTextContent(
      "metadata profile 4 is in use by one or more artists and cannot be deleted",
    );
    await user.click(confirm.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.getByText("Singles only")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "More for Singles only" })).toHaveFocus(),
    );
  });

  it("says so when there are no profiles", async () => {
    profiles([]);
    renderGroup();

    expect(await screen.findByText("No album types.")).toBeInTheDocument();
  });

  it.each([
    ["kind", { kind: "Bootlegs" }],
    ["release type", { allowed_release_types: ["Single", "Bootleg"] }],
  ])(
    "offers no editor for a profile with a %s this client does not know, and says why",
    async (_, unknown) => {
      const user = userEvent.setup();
      profiles([{ ...SINGLES, ...unknown }]);
      renderGroup();

      expect(await screen.findByText("Can't edit")).toBeInTheDocument();
      expect(
        screen.getByText(
          "This profile uses a kind or release type this version of cider doesn't know.",
        ),
      ).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Edit Singles only" })).toBeDisabled();
      await openMenu(user, "Singles only");
      expect(await screen.findByRole("menuitem", { name: "Delete" })).toBeInTheDocument();
    },
  );

  it("fails visibly when the profiles cannot load", async () => {
    server.use(
      http.get("/api/metadata-profiles", () => apiError(500, "internal", "database is locked")),
    );
    renderGroup();

    expect(await screen.findByText("Couldn't load album types")).toBeInTheDocument();
    expect(screen.getByText("database is locked")).toBeInTheDocument();
  });
});

describe("MetadataProfilesGroup on the phone", () => {
  it("keeps Delete in a menu on an album type it cannot edit", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    server.use(
      http.get("/api/metadata-profiles", () =>
        HttpResponse.json([{ ...SINGLES, kind: "FromTheFuture" }]),
      ),
      http.delete("/api/metadata-profiles/:id", ({ params }) => {
        deletes.push(String(params.id));
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderGroup();

    await user.click(await screen.findByRole("button", { name: "More for Singles only" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog", { name: "Delete “Singles only”?" }));
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(deletes).toEqual(["4"]));
  });

  it("draws each album type as a row alone and deletes a custom one from its editor", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    server.use(
      http.get("/api/metadata-profiles", () => HttpResponse.json([STANDARD, SINGLES])),
      http.delete("/api/metadata-profiles/:id", ({ params }) => {
        deletes.push(String(params.id));
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderGroup();

    await screen.findByText("Singles only");
    expect(screen.queryByRole("button", { name: /^More for/ })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /^Standard/ }));
    const seeded = within(await screen.findByRole("dialog", { name: "Edit Standard" }));
    expect(seeded.queryByRole("button", { name: "Delete" })).not.toBeInTheDocument();
    await user.click(seeded.getByRole("button", { name: "Cancel" }));

    await user.click(screen.getByRole("button", { name: /^Singles only/ }));
    const editor = within(await screen.findByRole("dialog", { name: "Edit Singles only" }));
    await user.click(editor.getByRole("button", { name: "Delete" }));
    const confirm = within(await screen.findByRole("dialog", { name: "Delete “Singles only”?" }));
    await user.click(confirm.getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(deletes).toEqual(["4"]));
  });
});
