import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import { edgeStripeClasses } from "@/test/edge-stripes";

const SRC = join(dirname(fileURLToPath(import.meta.url)), "..");
const SOURCE = /\.(?:ts|tsx|css)$/;
const NOT_UI = /(?:\.test\.tsx?$|^test\/|^types\/)/;
const STRING = /"[^"\n]*"|`[^`]*`/g;

function uiSources(): string[] {
  return readdirSync(SRC, { recursive: true, encoding: "utf8" })
    .filter((path) => SOURCE.test(path) && !NOT_UI.test(path))
    .sort();
}

function stripesIn(path: string): string[] {
  const text = readFileSync(join(SRC, path), "utf8");
  return [...text.matchAll(STRING)].flatMap((literal) =>
    edgeStripeClasses(literal[0].slice(1, -1).split(/\s+/)).map((name) => {
      const line = text.slice(0, literal.index).split("\n").length;
      return `${path}:${line} ${name}`;
    }),
  );
}

describe("edge stripes", () => {
  it("are drawn nowhere in the UI", () => {
    expect(uiSources().flatMap(stripesIn)).toEqual([]);
  });

  it("are told apart from the structural borders and hit areas that stay", () => {
    expect(edgeStripeClasses(["border-l-3", "border-l-status-failed-dot"])).toEqual([
      "border-l-3",
      "border-l-status-failed-dot",
    ]);
    expect(edgeStripeClasses(["shadow-[inset_3px_0_0_var(--status-available-dot)]"])).toHaveLength(
      1,
    );
    expect(edgeStripeClasses(["before:absolute", "before:w-0.75", "before:bg-link"])).toEqual([
      "before:w-0.75",
    ]);
    expect(edgeStripeClasses(["absolute", "left-0", "w-0.75", "bg-link"])).toEqual(["w-0.75"]);
    expect(
      edgeStripeClasses([
        "lg:border-l",
        "lg:border-border",
        "max-lg:border-l-0",
        "border-r",
        "border-x-0",
        "data-[state=checked]:shadow-[inset_0_0_0_1px_var(--color-link)]",
        "data-[size=target]:before:inset-y-3",
        "data-[size=target]:before:bg-primary",
        "after:absolute",
        "after:inset-0",
      ]),
    ).toEqual([]);
  });
});
