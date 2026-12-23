import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { StatusChip } from "@/components/primitives/status-chip";
import type { ChipStatus } from "@/lib/status/chip";
import { DISABLED, healthChip } from "@/lib/status/connections";
import { libraryChip } from "@/lib/status/library";
import {
  classesOf,
  expectContrast,
  expectMark,
  expectText,
  fill,
  stateColour,
  THEME_NAMES,
} from "@/test/contrast";

const TONES: readonly ChipStatus[] = [
  libraryChip("available"),
  libraryChip("missing"),
  healthChip("unhealthy"),
  libraryChip("downloading"),
  libraryChip("upcoming"),
  libraryChip("optional"),
];

function dotOf(word: string): Element | null {
  return screen.getByText(word).querySelector("span[aria-hidden]");
}

describe("StatusChip", () => {
  it.each(["chip", "line", "inline"] as const)(
    "always renders the word beside a dot as a %s",
    (variant) => {
      render(
        <>
          {TONES.map((status) => (
            <StatusChip key={status.word} status={status} variant={variant} />
          ))}
        </>,
      );
      for (const status of TONES) {
        const chip = screen.getByText(status.word);
        expect(chip).toHaveTextContent(new RegExp(`^${status.word}$`));
        expect(dotOf(status.word), `${status.word} has its dot`).not.toBeNull();
      }
    },
  );

  it("draws the chip as a bordered 24px pill and the line without one", () => {
    render(
      <>
        <StatusChip status={libraryChip("missing")} />
        <StatusChip status={libraryChip("upcoming")} variant="line" />
      </>,
    );
    expect(screen.getByText("Missing")).toHaveClass("h-6", "rounded-full", "border-border");
    const line = screen.getByText("Upcoming");
    expect(line).not.toHaveClass("border");
    expect(line).not.toHaveClass("h-6");
    expect(line).not.toHaveClass("rounded-full");
  });

  it("draws the inline line as running text, its dot inline beside the word", () => {
    render(
      <p className="truncate">
        <StatusChip status={libraryChip("missing")} variant="inline" />
      </p>,
    );
    const line = screen.getByText("Missing");
    expect(line).toHaveClass("inline");
    expect(line).not.toHaveClass("inline-flex");
    expect(line).not.toHaveClass("border");
    expect(dotOf("Missing")).toHaveClass("inline-block", "mr-1.5", "align-middle");
  });

  it("draws the word alone in its tone, without a dot or a pill", () => {
    render(<StatusChip status={libraryChip("missing")} variant="word" />);
    const word = screen.getByText("Missing");
    expect(word).toHaveTextContent(/^Missing$/);
    expect(word).toHaveClass("text-status-missing");
    expect(word).not.toHaveClass("border");
    expect(dotOf("Missing")).toBeNull();
  });

  it("draws a hollow dot for an off status and a filled one otherwise", () => {
    render(
      <>
        <StatusChip status={libraryChip("optional")} />
        <StatusChip status={libraryChip("available")} />
      </>,
    );
    expect(dotOf("Optional")).toHaveClass("border-muted-foreground");
    expect(classesOf(dotOf("Optional")).some((c) => c.startsWith("bg-"))).toBe(false);
    expect(dotOf("Available")).toHaveClass("bg-status-available-dot");
  });

  it("draws an off chip's ring 11 px across and an off line's 8 px, inline too, as drawn", () => {
    render(
      <>
        <StatusChip status={libraryChip("optional")} />
        <StatusChip status={DISABLED} variant="line" />
        <StatusChip status={libraryChip("optional")} variant="inline" />
      </>,
    );
    const [chipRing, inlineRing] = screen
      .getAllByText("Optional")
      .map((status) => status.querySelector("span[aria-hidden]"));
    expect(chipRing).toHaveClass("size-2.75");
    expect(dotOf(DISABLED.word)).toHaveClass("size-2");
    expect(dotOf(DISABLED.word)).not.toHaveClass("size-2.75");
    expect(inlineRing).toHaveClass("size-2");
    expect(inlineRing).not.toHaveClass("size-2.75");
  });
});

describe("StatusChip palette A contrast", () => {
  it.each(["--background", "--card"])(
    "keeps every tone's word at AA and its dot at 3:1 on %s",
    (surface) => {
      render(
        <>
          {TONES.map((status) => (
            <StatusChip key={status.word} status={status} />
          ))}
        </>,
      );
      for (const status of TONES) {
        const chip = classesOf(screen.getByText(status.word));
        expectText(`${status.word} word`, chip, [surface]);
        const dot = classesOf(dotOf(status.word));
        if (status.tone === "off") {
          for (const theme of THEME_NAMES) {
            expectContrast(
              `${theme} ${status.word} hollow dot`,
              stateColour(theme, dot, "border", [""]),
              fill(theme, [chip, surface]),
              3,
            );
          }
        } else {
          expectMark(`${status.word} dot`, dot, [chip, surface]);
        }
      }
    },
  );
});
