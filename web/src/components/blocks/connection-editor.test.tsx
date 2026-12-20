import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { usePaneEditor } from "@/components/blocks/connection-editor";
import { renderWithProviders } from "@/test/render";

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
