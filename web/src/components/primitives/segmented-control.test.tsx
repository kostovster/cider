import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { SegmentedControl } from "@/components/primitives/segmented-control";
import { CHECKED, classesOf, expectText, NON_TEXT, UNCHECKED } from "@/test/contrast";

type Mode = "off" | "report" | "delete";

const OPTIONS = [
  { value: "off", label: "Off" },
  { value: "report", label: "Report only", description: "Lists what would be deleted." },
  { value: "delete", label: "Delete watched", tone: "danger" },
] as const;

function Harness({ onValueChange }: { onValueChange?: (v: Mode) => void }) {
  const [value, setValue] = useState<Mode>("off");
  return (
    <SegmentedControl<Mode>
      label="Mode"
      value={value}
      onValueChange={(v) => {
        setValue(v);
        onValueChange?.(v);
      }}
      options={OPTIONS}
    />
  );
}

describe("SegmentedControl", () => {
  it("renders a labelled radiogroup with aria-checked on each option", () => {
    render(<Harness />);

    const group = screen.getByRole("radiogroup", { name: "Mode" });
    const radios = within(group).getAllByRole("radio");
    expect(radios.map((r) => r.textContent)).toEqual(["Off", "Report only", "Delete watched"]);
    expect(within(group).getByRole("radio", { name: "Off" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    expect(within(group).getByRole("radio", { name: "Report only" })).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("changes the selection on click and reports the typed value", async () => {
    const onValueChange = vi.fn();
    const user = userEvent.setup();
    render(<Harness onValueChange={onValueChange} />);

    await user.click(screen.getByRole("radio", { name: "Delete watched" }));

    expect(onValueChange).toHaveBeenCalledWith("delete");
    expect(screen.getByRole("radio", { name: "Delete watched" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
  });

  it("moves the selection with the arrow keys", async () => {
    const onValueChange = vi.fn();
    const user = userEvent.setup();
    render(<Harness onValueChange={onValueChange} />);

    await user.click(screen.getByRole("radio", { name: "Off" }));
    // Held down: radix moves focus on a timer and selects only while an arrow key is down.
    await user.keyboard("{ArrowRight>}");
    await waitFor(() => expect(onValueChange).toHaveBeenLastCalledWith("report"));
    await user.keyboard("{/ArrowRight}");

    expect(screen.getByRole("radio", { name: "Report only" })).toHaveFocus();
    expect(screen.getByRole("radio", { name: "Report only" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
  });

  it("marks the selected option with a check icon, not colour alone", async () => {
    const user = userEvent.setup();
    render(<Harness />);

    const off = screen.getByRole("radio", { name: "Off" });
    const report = screen.getByRole("radio", { name: "Report only" });
    expect(off.querySelector("svg")).not.toBeNull();
    expect(report.querySelector("svg")).toBeNull();

    await user.click(report);
    expect(off.querySelector("svg")).toBeNull();
    expect(report.querySelector("svg")).not.toBeNull();
  });

  it("gives a danger option the status-failed tone when it is selected", () => {
    render(<Harness />);

    expect(screen.getByRole("radio", { name: "Delete watched" })).toHaveClass(
      "data-[state=checked]:text-status-failed",
    );
    expect(screen.getByRole("radio", { name: "Report only" })).not.toHaveClass(
      "data-[state=checked]:text-status-failed",
    );
  });

  it("describes the group with the selected option's description", async () => {
    const user = userEvent.setup();
    render(<Harness />);

    const group = screen.getByRole("radiogroup", { name: "Mode" });
    expect(group).not.toHaveAttribute("aria-describedby");

    await user.click(screen.getByRole("radio", { name: "Report only" }));
    expect(group).toHaveAccessibleDescription("Lists what would be deleted.");
  });

  it("blocks changes while disabled", async () => {
    const onValueChange = vi.fn();
    const user = userEvent.setup();
    render(
      <SegmentedControl<Mode>
        label="Mode"
        value="off"
        onValueChange={onValueChange}
        options={OPTIONS}
        disabled
      />,
    );

    await user.click(screen.getByRole("radio", { name: "Report only" }));
    expect(onValueChange).not.toHaveBeenCalled();
    expect(screen.getByRole("radio", { name: "Report only" })).toBeDisabled();
  });
});

describe("SegmentedControl palette A contrast", () => {
  it.each(["report", "delete"] as const)(
    "keeps unselected labels at AA and checks the %s choice at 3:1",
    (value) => {
      render(
        <SegmentedControl<Mode>
          label="Mode"
          value={value}
          onValueChange={() => undefined}
          options={OPTIONS}
        />,
      );
      const track = classesOf(screen.getByRole("radiogroup", { name: "Mode" }));
      const off = classesOf(screen.getByRole("radio", { name: "Off" }));
      expectText("unselected segment", off, [track, "--card"], { variants: UNCHECKED });
      const selected = screen.getByRole("radio", { checked: true });
      expect(selected.querySelector("svg"), "the selected segment's check").not.toBeNull();
      expectText("selected segment's check", classesOf(selected), [track, "--card"], {
        variants: CHECKED,
        floor: NON_TEXT,
      });
    },
  );
});
