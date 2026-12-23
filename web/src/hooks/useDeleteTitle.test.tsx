import { describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";

import { ApiError } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { SEVERANCE } from "@/test/add-title";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { stubDesktop } from "@/test/music";

type TitleDelete = Parameters<ReturnType<typeof useDeleteTitle>["deleteTitle"]>[0];

const MOBLAND: Omit<TitleDelete, "remove"> = {
  name: "MobLand",
  kind: "series",
  id: 1,
  leaving: "MobLand, its 20 episodes and their history leave cider.",
  leaveFor: "/admin/series",
};

function Harness({ title, onDone }: { title: TitleDelete; onDone: (deleted: boolean) => void }) {
  const { deleteTitle, dialog } = useDeleteTitle();
  return (
    <>
      <Toaster />
      <button type="button" onClick={() => void deleteTitle(title).then(onDone)}>
        open
      </button>
      {dialog}
    </>
  );
}

async function open(
  title: TitleDelete,
  onDone: (deleted: boolean) => void = () => {},
  queryClient = testQueryClient(),
) {
  const user = userEvent.setup();
  renderWithProviders(<Harness title={title} onDone={onDone} />, ["/"], { queryClient });
  await user.click(screen.getByRole("button", { name: "open" }));
  return { user, dialog: await screen.findByRole("dialog") };
}

describe("useDeleteTitle", () => {
  it("opens with one unticked 'Also delete files' box and no detail", async () => {
    stubDesktop();
    const { dialog } = await open({ ...MOBLAND, remove: vi.fn() });

    expect(dialog).toHaveAccessibleName("Delete MobLand?");
    expect(
      within(dialog).getByText("MobLand, its 20 episodes and their history leave cider."),
    ).toBeInTheDocument();
    const box = within(dialog).getByRole("checkbox", { name: "Also delete files" });
    expect(box).not.toBeChecked();
    expect(box).toHaveAccessibleDescription("");
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(1);
    expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Delete series" })).toBeInTheDocument();
    expect(dialog).toHaveClass("sm:max-w-[480px]");
    expect(dialog).toHaveFocus();
  });

  it("keeps the files unless the box is ticked, then toasts the delete", async () => {
    const remove = vi.fn(() => Promise.resolve());
    const onDone = vi.fn();
    const { user, dialog } = await open({ ...MOBLAND, remove }, onDone);

    await user.click(within(dialog).getByRole("button", { name: "Delete series" }));

    await waitFor(() => expect(onDone).toHaveBeenCalledWith(true));
    expect(remove).toHaveBeenCalledWith(false);
    expect(await screen.findByText("Deleted “MobLand”")).toBeInTheDocument();
  });

  it("drops the title's own reads and lets a lookup offer it again", async () => {
    const queryClient = testQueryClient();
    const lookup = queryKeys.seriesLookup("mobland", undefined);
    queryClient.setQueryData(queryKeys.series(1), {});
    queryClient.setQueryData(lookup, [{ ...SEVERANCE, library: { id: 1, held: true } }]);
    const onDone = vi.fn();
    const { user, dialog } = await open(
      { ...MOBLAND, remove: () => Promise.resolve() },
      onDone,
      queryClient,
    );

    await user.click(within(dialog).getByRole("button", { name: "Delete series" }));

    await waitFor(() => expect(onDone).toHaveBeenCalledWith(true));
    expect(queryClient.getQueryData(queryKeys.series(1))).toBeUndefined();
    expect(queryClient.getQueryData(lookup)).toEqual([{ ...SEVERANCE, library: null }]);
  });

  it("deletes the files once the box is ticked", async () => {
    const remove = vi.fn(() => Promise.resolve());
    const { user, dialog } = await open({ ...MOBLAND, remove });

    await user.click(within(dialog).getByRole("checkbox", { name: "Also delete files" }));
    await user.click(within(dialog).getByRole("button", { name: "Delete series" }));

    await waitFor(() => expect(remove).toHaveBeenCalledWith(true));
  });

  it("keeps a refused delete in the dialog with its reason, and toasts nothing", async () => {
    const remove = vi.fn(() =>
      Promise.reject(new ApiError(409, "conflict", "MobLand is being imported right now.")),
    );
    const onDone = vi.fn();
    const { user, dialog } = await open({ ...MOBLAND, remove }, onDone);

    await user.click(within(dialog).getByRole("button", { name: "Delete series" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "MobLand is being imported right now.",
    );
    expect(onDone).not.toHaveBeenCalled();
    expect(screen.queryByText("Deleted “MobLand”")).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(onDone).toHaveBeenCalledWith(false));
  });

  it("is a bottom sheet on the phone, the delete full width above Cancel", async () => {
    const { dialog } = await open({ ...MOBLAND, remove: vi.fn() });

    expect(dialog).toHaveClass("bottom-0", "rounded-t-2xl");
    const buttons = within(dialog).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual(["Delete series", "Cancel"]);
    for (const button of buttons) {
      expect(button).toHaveClass("h-11", "w-full");
    }
  });
});
