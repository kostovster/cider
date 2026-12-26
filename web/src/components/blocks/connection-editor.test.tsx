import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { usePaneEditor } from "@/components/blocks/connection-editor";
import { DownloadClientEditor } from "@/components/blocks/download-client-editor";
import { IndexerEditor } from "@/components/blocks/indexer-editor";
import { holdClosing } from "@/test/closing";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";

interface Item {
  readonly id: number;
  readonly name: string;
}

interface Values {
  name: string;
}

const ITEM: Item = { id: 1, name: "Alpha" };

function Harness({ onSwitch }: { onSwitch: () => void }) {
  const [listed, setListed] = useState<readonly Item[]>([ITEM]);
  const editor = usePaneEditor<Values, Item, "new">({
    resolver: (values) => Promise.resolve({ values, errors: {} }),
    defaults: (target) => ({ name: target?.stored?.name ?? "" }),
    guardId: () => "sources.indexers",
    guardLabel: () => "Item",
    create: () => Promise.resolve(),
    update: () => Promise.resolve(),
    listKey: ["records"],
    saveFailed: () => "Failed to save.",
    listed,
    onSwitch,
  });
  return (
    <>
      <button type="button" onClick={() => editor.open({ stored: ITEM })}>
        Open
      </button>
      <button type="button" onClick={() => setListed([])}>
        Remove
      </button>
      <p>Holding: {editor.target?.stored?.name ?? "nothing"}</p>
    </>
  );
}

describe("usePaneEditor", () => {
  it("switches through onSwitch when the held record leaves the list", async () => {
    const user = userEvent.setup();
    const onSwitch = vi.fn();
    renderWithProviders(<Harness onSwitch={onSwitch} />);

    await user.click(screen.getByRole("button", { name: "Open" }));
    expect(screen.getByText("Holding: Alpha")).toBeInTheDocument();
    expect(onSwitch).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: "Remove" }));
    expect(await screen.findByText("Holding: nothing")).toBeInTheDocument();
    expect(onSwitch).toHaveBeenCalledTimes(2);
  });
});

describe("the setup guide's connection dialogs", () => {
  function AddIndexer() {
    const [open, setOpen] = useState(false);
    return (
      <>
        <button type="button" onClick={() => setOpen(true)}>
          Open
        </button>
        <IndexerEditor open={open} onOpenChange={setOpen} guardId="wizard.indexers" />
      </>
    );
  }

  function AddClient() {
    const [open, setOpen] = useState(false);
    return (
      <>
        <button type="button" onClick={() => setOpen(true)}>
          Open
        </button>
        <DownloadClientEditor
          open={open}
          onOpenChange={setOpen}
          guardId="wizard.download-clients"
        />
      </>
    );
  }

  const EDITORS = [
    ["Add indexer", AddIndexer, ""],
    ["Add download client", AddClient, "qBittorrent"],
  ] as const;

  beforeEach(() => server.use(http.get("/api/download-clients", () => HttpResponse.json([]))));

  async function discardTyped(title: string) {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    await user.click(screen.getByRole("button", { name: "Open" }));
    const dialog = await screen.findByRole("dialog", { name: title });
    const name = within(dialog).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "typed by hand");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    return { user, dialog, name };
  }

  it.each(EDITORS)("%s closes with what was typed, and takes nothing more", async (title, Add) => {
    holdClosing();
    renderWithProviders(<Add />);

    const { user, dialog, name } = await discardTyped(title);

    await waitFor(() => expect(dialog).toHaveAttribute("data-state", "closed"));
    expect(name).toHaveValue("typed by hand");
    expect(name.closest("[inert]")).not.toBeNull();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog", { name: "Discard changes?" })).toHaveAttribute(
      "data-state",
      "closed",
    );
  });

  it.each(EDITORS)("%s starts anew the next time", async (title, Add, first) => {
    renderWithProviders(<Add />);
    const { user, dialog } = await discardTyped(title);
    await waitFor(() => expect(dialog).not.toBeInTheDocument());

    await user.click(screen.getByRole("button", { name: "Open" }));

    const next = await screen.findByRole("dialog", { name: title });
    expect(within(next).getByLabelText("Name")).toHaveValue(first);
  });
});
