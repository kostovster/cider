import { describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";

import { ApiError } from "@/lib/api";
import { useDeleteFile } from "@/hooks/useDeleteFile";

type FileDelete = Parameters<ReturnType<typeof useDeleteFile>["deleteFile"]>[0];

const BIRDLAND = "/library/tv/MobLand/Season 02/MobLand - S02E05 - Birdland WEBDL-1080p.mkv";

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
  const remove =
    file.remove ??
    vi.fn(() => Promise.resolve({ blocklisted: false, blocklist_unresolved: false }));
  render(<Harness file={{ path: BIRDLAND, detail: "S2E5 · 2.9 GB", refresh, ...file, remove }} />);
  await user.click(screen.getByRole("button", { name: "open" }));
  return { user, refresh, remove, dialog: await screen.findByRole("dialog") };
}

describe("useDeleteFile", () => {
  it("opens the R2-07 one-file delete: Delete from disk ticked, Blocklist an opt-in", async () => {
    const { dialog } = await open({});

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
      remove: vi.fn(() => Promise.resolve({ blocklisted: true, blocklist_unresolved: false })),
    });

    await user.click(within(dialog).getByRole("checkbox", { name: "Blocklist this release" }));
    await user.click(within(dialog).getByRole("button", { name: "Delete file" }));

    expect(
      await screen.findByText("File deleted; the release it came from won't be downloaded again"),
    ).toBeInTheDocument();
    expect(remove).toHaveBeenCalledWith(true, true);
    expect(refresh).toHaveBeenCalledTimes(1);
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
