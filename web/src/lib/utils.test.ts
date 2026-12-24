import { readFileSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, it } from "vitest";

import { cn, unreachable } from "@/lib/utils";

// The type-scale steps globals.css declares as `--text-<step>`, read from the stylesheet so a
// step added there without teaching cn() fails here.
const css = readFileSync(join(process.cwd(), "src/styles/globals.css"), "utf8");
const STEPS = [...css.matchAll(/^\s*--text-([a-z0-9-]+):/gm)]
  .map((m) => m[1] ?? "")
  .filter((step) => !step.includes("--"));

describe("cn", () => {
  it("finds the type scale in the stylesheet", () => {
    expect(STEPS.length).toBeGreaterThan(0);
  });

  it.each(STEPS)("keeps text-%s beside a text colour, in either order", (step) => {
    expect(cn(`text-${step}`, "text-muted-foreground")).toBe(`text-${step} text-muted-foreground`);
    expect(cn("text-link", `text-${step}`)).toBe(`text-link text-${step}`);
  });

  it.each(STEPS)("orders text-%s against another font size: the later one wins", (step) => {
    expect(cn(`text-${step}`, "text-sm")).toBe("text-sm");
    expect(cn("text-sm", `text-${step}`)).toBe(`text-${step}`);
  });

  it.each([
    ["outline-hidden", "outline-none"],
    ["pr-(--inset-right)", "pr-4"],
    ["max-h-[90dvh]", "max-h-none"],
  ])("reads the class names of Tailwind 4: %s gives way to %s", (earlier, later) => {
    expect(cn(earlier, later)).toBe(later);
  });
});

type Light = "on" | "off";

function lightWord(light: Light): string {
  switch (light) {
    case "on":
      return "On";
    case "off":
      return "Off";
    default:
      return unreachable(light, `Unhandled light: ${String(light)}`);
  }
}

describe("unreachable", () => {
  it("throws an Error carrying exactly its message for a value the types ruled out", () => {
    // A served value outside the union, as untyped JSON can carry one.
    const served = JSON.parse('"dim"') as Light;
    expect(() => lightWord(served)).toThrow(new Error("Unhandled light: dim"));
  });
});
