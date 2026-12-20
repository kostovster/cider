import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { SettingsSwitchRow, SwitchSaveStatus } from "@/components/blocks/settings-switch-row";
import type { AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";

function stateWith(overrides: Partial<AutosaveSwitchState> = {}): AutosaveSwitchState {
  return {
    checked: false,
    disabled: false,
    onCheckedChange: () => undefined,
    status: "idle",
    statusText: "",
    confirmDialog: null,
    ...overrides,
  };
}

const LABEL = "Remove imported torrents";

describe("SettingsSwitchRow", () => {
  it("labels the switch and describes it with the description", () => {
    render(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        description="Stops seeding once every file has imported."
        state={stateWith({ checked: true })}
      />,
    );

    const toggle = screen.getByRole("switch", { name: LABEL });
    expect(toggle).toHaveAttribute("id", "remove-imported");
    expect(toggle).toHaveAttribute("aria-checked", "true");
    expect(toggle).toHaveAccessibleDescription("Stops seeding once every file has imported.");
  });

  it("announces the save status in a polite live region", () => {
    const { rerender } = render(
      <SettingsSwitchRow id="remove-imported" label={LABEL} state={stateWith()} />,
    );
    const status = screen.getByRole("status");
    expect(status).toHaveAttribute("aria-live", "polite");
    expect(status).toBeEmptyDOMElement();

    rerender(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        state={stateWith({ status: "saving", statusText: "Saving…" })}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Saving…");

    rerender(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        state={stateWith({ status: "error", statusText: "Couldn't save: disk full" })}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Couldn't save: disk full");
  });

  it("forwards toggles and clicks on the label to the state", async () => {
    const onCheckedChange = vi.fn();
    const user = userEvent.setup();
    render(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        state={stateWith({ onCheckedChange })}
      />,
    );

    await user.click(screen.getByRole("switch", { name: LABEL }));
    expect(onCheckedChange).toHaveBeenLastCalledWith(true);
    await user.click(screen.getByText(LABEL));
    expect(onCheckedChange).toHaveBeenCalledTimes(2);
  });

  it("makes the whole row the switch's label, so a tap anywhere on it toggles", async () => {
    const onCheckedChange = vi.fn();
    const user = userEvent.setup();
    const description = "Stops seeding once every file has imported.";
    render(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        description={description}
        state={stateWith({ onCheckedChange, statusText: "Saved" })}
      />,
    );

    const toggle = screen.getByRole<HTMLButtonElement>("switch", { name: LABEL });
    const [row] = toggle.labels;
    expect(row).toContainElement(toggle);
    expect(row).toContainElement(screen.getByText(description));
    expect(row).toContainElement(screen.getByRole("status"));
    await user.click(screen.getByText(description));
    expect(onCheckedChange).toHaveBeenLastCalledWith(true);
  });

  it("is disabled while the value is loading and mounts the confirm dialog", () => {
    render(
      <SettingsSwitchRow
        id="remove-imported"
        label={LABEL}
        state={stateWith({
          checked: undefined,
          disabled: true,
          confirmDialog: <div role="dialog" aria-label="Confirm change" />,
        })}
      />,
    );

    const toggle = screen.getByRole("switch", { name: LABEL });
    expect(toggle).toBeDisabled();
    expect(toggle).toHaveAttribute("aria-checked", "false");
    expect(screen.getByRole("dialog", { name: "Confirm change" })).toBeInTheDocument();
  });
});

describe("SwitchSaveStatus", () => {
  it("quiet, keeps Saving… for screen readers and shows a failure", () => {
    const { rerender } = render(
      <SwitchSaveStatus state={stateWith({ status: "saving", statusText: "Saving…" })} quiet />,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Saving…");
    expect(screen.getByRole("status")).toHaveClass("sr-only");

    rerender(
      <SwitchSaveStatus
        state={stateWith({ status: "error", statusText: "Couldn't save: disk full" })}
        quiet
      />,
    );
    expect(screen.getByRole("status")).not.toHaveClass("sr-only");
    expect(screen.getByRole("status")).toHaveClass("text-status-failed");
  });
});
