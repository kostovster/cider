import { useState } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { vi } from "vitest";
import { Tv } from "lucide-react";

import { EditPaneRow, RowSection } from "@/components/blocks/edit-pane";
import { useEditPane } from "@/components/blocks/edit-pane-state";
import { factChip } from "@/lib/status/chip";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";

const CONNECTED = factChip("available", "Connected");

function Plex({ onSaved }: { onSaved?: () => void }) {
  const [server, setServer] = useState("http://192.0.2.10:32400");
  const [saved, setSaved] = useState(server);
  const pane = useEditPane("plex-server");
  return (
    <RowSection anchor="plex-server" title="Plex">
      <EditPaneRow
        icon={Tv}
        title="Plex"
        chip={CONNECTED}
        facts="192.0.2.10:32400 · Movies"
        phoneFacts="192.0.2.10"
        pane={pane}
        isDirty={server !== saved}
        onDiscard={() => setServer(saved)}
      >
        <label>
          Server
          <input value={server} onChange={(event) => setServer(event.target.value)} />
        </label>
        <button type="button">Test</button>
        <button
          type="button"
          onClick={() => {
            setSaved(server);
            pane.close();
            onSaved?.();
          }}
        >
          Save
        </button>
      </EditPaneRow>
    </RowSection>
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("EditPaneRow", () => {
  it("opens its fields and Test under the row from lg, Edit turning into Close", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderWithProviders(<Plex />);
    const row = screen.getByRole("region", { name: "Plex" });
    expect(within(row).queryByLabelText("Server")).not.toBeInTheDocument();
    expect(within(row).getByText("192.0.2.10:32400 · Movies")).toBeInTheDocument();

    await user.click(within(row).getByRole("button", { name: "Edit Plex" }));

    expect(within(row).getByLabelText("Server")).toBeInTheDocument();
    expect(within(row).getByRole("button", { name: "Test" })).toBeInTheDocument();
    await user.click(within(row).getByRole("button", { name: "Close Plex" }));
    expect(within(row).queryByLabelText("Server")).not.toBeInTheDocument();
  });

  it("asks before a dirty pane's Close drops the edit, and keeps it on Keep editing", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderWithProviders(<Plex />);
    await user.click(screen.getByRole("button", { name: "Edit Plex" }));
    await user.type(screen.getByLabelText("Server"), "1");

    await user.click(screen.getByRole("button", { name: "Close Plex" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(screen.getByLabelText("Server")).toHaveValue("http://192.0.2.10:324001");

    await user.click(screen.getByRole("button", { name: "Close Plex" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    expect(screen.queryByLabelText("Server")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Edit Plex" }));
    expect(screen.getByLabelText("Server")).toHaveValue("http://192.0.2.10:32400");
  });

  it("closes once its form saved", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const onSaved = vi.fn();
    renderWithProviders(<Plex onSaved={onSaved} />);
    await user.click(screen.getByRole("button", { name: "Edit Plex" }));
    await user.type(screen.getByLabelText("Server"), "1");

    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(onSaved).toHaveBeenCalledOnce();
    expect(screen.queryByLabelText("Server")).not.toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it.each([
    ["desktop", stubDesktop],
    ["phone", () => undefined],
  ])("opens its pane on a link to its anchor, %s", (_layout, stub) => {
    stub();
    renderWithProviders(<Plex />, ["/admin/settings/plex#plex-server"]);

    expect(screen.getByLabelText("Server")).toBeInTheDocument();
  });

  it("is one row on the phone that opens the same pane under it", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Plex />);
    const row = screen.getByRole("button", { name: /^Plex/ });
    expect(row).toHaveAttribute("aria-expanded", "false");
    expect(row).toHaveTextContent("Connected · 192.0.2.10");

    await user.click(row);

    expect(row).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByLabelText("Server")).toBeInTheDocument();
    await user.click(row);
    expect(screen.queryByLabelText("Server")).not.toBeInTheDocument();
  });
});
