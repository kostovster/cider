import { describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";

import { ApiError } from "@/lib/api";
import { useDeleteFile } from "@/hooks/useDeleteFile";

type FileDelete = Parameters<ReturnType<typeof useDeleteFile>["deleteFile"]>[0];

const BIRDLAND = "/library/tv/MobLand/Season 02/MobLand - S02E05 - Birdland WEBDL-1080p.mkv";
const NOTHING_ASKED = {
  blocklisted: false,
  barred_for_track: false,
  blocklist_unresolved: false,
};

function Harness({ file }: { file: FileDelete }) {
  const { deleteFile, dialog } = useDeleteFile();
  return (
    <>
      <Toaster />
      <button type="button" onClick={() => void deleteFile(file)}>
        open
      </button>
      {dialog}
    </>
  );
}

async function open(file: Partial<FileDelete>) {
  const user = userEvent.setup();
  const refresh = vi.fn();
  const remove = file.remove ?? vi.fn(() => Promise.resolve(NOTHING_ASKED));
  render(
    <Harness
      file={{
        path: BIRDLAND,
        detail: "S2E5 · 2.9 GB",
        anotherCopy: { missingTracks: 0 },
        refresh,
        ...file,
        remove,
      }}
    />,
  );
  await user.click(screen.getByRole("button", { name: "open" }));
  return { user, refresh, remove, dialog: await screen.findByRole("dialog") };
}

describe("useDeleteFile", () => {
  it("opens the R2-07 one-file delete: Delete from disk ticked, the two others opt-ins", async () => {
    const { dialog } = await open({});

    const another = within(dialog).getByRole("checkbox", { name: "Get another copy" });
    expect(another).not.toBeChecked();
    expect(another).toHaveAccessibleDescription("Searches for one now");
    expect(dialog).toHaveAccessibleName("Delete this file?");
    expect(within(dialog).getByText("MobLand - S02E05 - Birdland WEBDL-1080p.mkv")).toHaveClass(
      "font-mono",
    );
    expect(within(dialog).getByText("S2E5 · 2.9 GB")).toBeInTheDocument();
    expect(within(dialog).getByRole("checkbox", { name: "Delete from disk" })).toBeChecked();
    const blocklist = within(dialog).getByRole("checkbox", { name: "Blocklist this release" });
    expect(blocklist).not.toBeChecked();
    expect(blocklist).toHaveAccessibleDescription("It won’t be grabbed again");
    expect(within(dialog).getByRole("button", { name: "Delete file" })).toBeInTheDocument();
  });

  it("sends both choices, toasts what the delete did, and refetches the list", async () => {
    const { user, dialog, remove, refresh } = await open({
      remove: vi.fn(() => Promise.resolve({ ...NOTHING_ASKED, blocklisted: true })),
    });

    await user.click(within(dialog).getByRole("checkbox", { name: "Blocklist this release" }));
    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    expect(
      await screen.findByText("File deleted; the release it came from won't be downloaded again"),
    ).toBeInTheDocument();
    expect(remove).toHaveBeenCalledWith({ kind: "delete", fromDisk: true, blocklist: true });
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("gets another copy: both boxes ticked and locked, the button named for it", async () => {
    const { user, dialog, remove, refresh } = await open({
      remove: vi.fn(() => Promise.resolve({ ...NOTHING_ASKED, blocklisted: true })),
    });

    await user.click(within(dialog).getByRole("checkbox", { name: "Get another copy" }));

    for (const name of ["Delete from disk", "Blocklist this release"]) {
      const box = within(dialog).getByRole("checkbox", { name });
      expect(box).toBeChecked();
      expect(box).toBeDisabled();
    }
    expect(within(dialog).queryByRole("button", { name: "Delete file" })).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Get another copy" }));

    expect(await screen.findByText("File deleted, searching for another copy")).toBeInTheDocument();
    expect(remove).toHaveBeenCalledWith({ kind: "get_another" });
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("says of a file downloaded for one song that its release is blocked for that song alone", async () => {
    const { user, dialog } = await open({
      forOneSong: true,
      remove: vi.fn(() => Promise.resolve({ ...NOTHING_ASKED, barred_for_track: true })),
    });

    const block = within(dialog).getByRole("checkbox", {
      name: "Block this release for this song",
    });
    expect(block).toHaveAccessibleDescription("It won’t be grabbed for this song again");
    await user.click(block);
    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    expect(
      await screen.findByText(
        "File deleted; the release it came from won't be downloaded for this song again",
      ),
    ).toBeInTheDocument();
  });

  it("counts the tracks the album already misses in what it searches for", async () => {
    const { dialog } = await open({ anotherCopy: { missingTracks: 10 } });

    expect(
      within(dialog).getByRole("checkbox", { name: "Get another copy" }),
    ).toHaveAccessibleDescription("Searches for one now, and for the album’s 10 missing tracks");
  });

  it("offers no other copy of a file cider never searches for", async () => {
    const { dialog } = await open({ anotherCopy: null });

    expect(within(dialog).queryByRole("checkbox", { name: "Get another copy" })).toBeNull();
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(2);
  });

  it("keeps a refused delete in the dialog, refetching when the file is already gone", async () => {
    const { user, dialog, refresh } = await open({
      remove: vi.fn(() => Promise.reject(new ApiError(404, "not_found", "That file is gone."))),
    });

    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("That file is gone.");
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(/File deleted/)).toBeNull();
  });

  it("leaves the list alone on a refusal that is not a missing file", async () => {
    const { user, dialog, refresh } = await open({
      remove: vi.fn(() => Promise.reject(new ApiError(500, "internal", "disk busy"))),
    });

    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("disk busy");
    await waitFor(() => expect(refresh).not.toHaveBeenCalled());
  });

  it("warns when the file backs more than one episode", async () => {
    const { dialog } = await open({ note: "This file backs 2 episodes." });

    expect(within(dialog).getByText("This file backs 2 episodes.")).toBeInTheDocument();
  });
});
