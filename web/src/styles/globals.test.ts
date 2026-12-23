import { readFileSync } from "node:fs";
import { dirname, join, resolve as resolvePath } from "node:path";

// Importing sonner puts its stylesheet in the document.
import "sonner";
import { describe, expect, it } from "vitest";

import { expectContrast, flatten, rgba, TEXT, THEME_NAMES } from "@/test/contrast";
import {
  css,
  DARK,
  encodedSrgb,
  FALLBACK,
  leafBlocks,
  merged,
  number,
  rawOf,
  resolve,
  ROOT,
  SHARED,
  THEME_INLINE,
  THEMES,
  token,
  topLevel,
  type Theme,
} from "@/test/palette";

// jsdom renders no stylesheet, so these tests pin the stylesheet itself: every
// semantic token resolves, through its var() chain, to its palette A value in
// TABLE below, the oklch fallback block carries the exact sRGB of every surface
// raw, and the retired names stay gone.

// oklch() spelled in percent (`52.7%`, `10%`) or as decimals compares equal.
function canonical(value: string): string {
  return value
    .replace(/oklch\(([^)]*)\)/g, (_, args: string) => {
      const [channels = "", alpha] = args.split("/").map((s) => s.trim());
      const [l = "", c = "", h = ""] = channels.split(/\s+/);
      const parts = [number(l), number(c), number(h)].map((n) => String(Number(n.toFixed(6))));
      const a = alpha === undefined ? "" : ` / ${Number(number(alpha).toFixed(6))}`;
      return `oklch(${parts.join(" ")}${a})`;
    })
    .replace(/\s+/g, " ")
    .trim();
}

// Per palette A token (trailing comment), the semantic tokens that carry it, then its
// light and dark values.
type Row = readonly [names: readonly string[], light: string, dark: string];
const ZINC_950 = "oklch(0.141 0.005 285.823)";
const ZINC_50 = "oklch(0.985 0 0)";
const SURFACE = ["oklch(0.967 0.001 286.375)", "oklch(0.274 0.006 286.033)"] as const;
const MUTED_FG = ["oklch(0.552 0.016 285.938)", "oklch(0.705 0.015 286.067)"] as const;
const FOREGROUNDS = ["--foreground", "--card-foreground", "--popover-foreground"];
const ON_SURFACE = ["--secondary-foreground", "--accent-foreground", "--sidebar-accent-foreground"];
const soft = (dot: string) => `color-mix(in srgb, ${dot} 15%, transparent)`;

function status(name: string, text: string, dot: string, dark: string): Row[] {
  return [
    [[`--status-${name}`], text, dark],
    [[`--status-${name}-dot`], dot, dark],
    [[`--status-${name}-soft`], soft(dot), soft(dark)],
  ];
}

const TABLE: readonly Row[] = [
  [["--background"], "oklch(1 0 0)", ZINC_950], // --bg
  [[...FOREGROUNDS, ...ON_SURFACE], ZINC_950, ZINC_50], // --fg
  [["--card", "--popover"], "oklch(1 0 0)", "oklch(0.21 0.006 285.885)"], // --card
  [["--secondary", "--muted", "--accent", "--sidebar-accent"], ...SURFACE], // --surface
  [["--muted-foreground", "--sidebar-foreground"], ...MUTED_FG], // --muted-fg
  [["--border", "--sidebar-border"], "oklch(0.92 0.004 286.32)", "oklch(1 0 0 / 10%)"], // --border
  [["--input"], "oklch(0.92 0.004 286.32)", "oklch(1 0 0 / 15%)"], // --input
  [["--ring", "--sidebar-ring"], "oklch(0.705 0.015 286.067)", "oklch(0.552 0.016 285.938)"], // --ring
  [["--destructive"], "oklch(0.577 0.245 27.325)", "oklch(0.704 0.191 22.216)"], // --destructive
  [["--sidebar"], ZINC_50, "oklch(0.21 0.006 285.885)"], // --sidebar
  [["--primary"], "oklch(0.488 0.243 264.376)", "oklch(0.424 0.199 265.638)"], // --primary
  [
    ["--primary-foreground", "--sidebar-primary-foreground"],
    "oklch(0.97 0.014 254.604)",
    "oklch(0.97 0.014 254.604)",
  ], // --primary-fg
  [["--sidebar-primary", "--link"], "oklch(0.488 0.243 264.376)", "oklch(0.623 0.214 259.815)"], // --link
  ...status(
    "available",
    "oklch(52.7% 0.154 150.069)",
    "oklch(62.7% 0.194 149.214)",
    "oklch(79.2% 0.209 151.711)",
  ), // --ok
  ...status(
    "missing",
    "oklch(55.5% 0.163 48.998)",
    "oklch(66.6% 0.179 58.318)",
    "oklch(82.8% 0.189 84.429)",
  ), // --miss
  ...status(
    "failed",
    "oklch(50.5% 0.213 27.518)",
    "oklch(57.7% 0.245 27.325)",
    "oklch(70.4% 0.191 22.216)",
  ), // --fail
  ...status(
    "downloading",
    "oklch(49.1% 0.27 292.581)",
    "oklch(54.1% 0.281 293.009)",
    "oklch(70.2% 0.183 293.541)",
  ), // --dl
  ...status(
    "upcoming",
    "oklch(50% 0.134 242.749)",
    "oklch(58.8% 0.158 241.966)",
    "oklch(74.6% 0.16 232.661)",
  ), // --up
  // Parts that need a value of their own in light: the scrim, the card shadow, the switch, the
  // image outline, the progress track and muted text on a fill.
  [
    ["--overlay"],
    `color-mix(in srgb, ${ZINC_950} 40%, transparent)`,
    `color-mix(in srgb, ${ZINC_950} 72%, transparent)`,
  ],
  [["--card-shadow"], `0 1px 2px color-mix(in srgb, ${ZINC_950} 8%, transparent)`, "0 0 #0000"],
  [["--switch-track"], MUTED_FG[0], SURFACE[1]],
  [["--switch-border"], MUTED_FG[0], "oklch(1 0 0 / 15%)"],
  [["--switch-thumb"], "oklch(1 0 0)", MUTED_FG[1]],
  [["--switch-thumb-checked"], "oklch(1 0 0)", ZINC_50],
  [["--switch-drawn-track"], MUTED_FG[0], "oklch(1 0 0 / 15%)"],
  [["--switch-drawn-thumb"], "oklch(1 0 0)", ZINC_50],
  [["--image-outline"], "oklch(0.92 0.004 286.32)", "transparent"],
  [["--progress-track"], "oklch(0.92 0.004 286.32)", SURFACE[1]],
  [["--muted-on-fill"], ZINC_950, MUTED_FG[1]],
];

const EXPECTED: Record<Theme, Record<string, string>> = {
  light: Object.fromEntries(TABLE.flatMap(([names, light]) => names.map((n) => [n, light]))),
  dark: Object.fromEntries(TABLE.flatMap(([names, , dark]) => names.map((n) => [n, dark]))),
};

describe("palette A tokens", () => {
  it.each(["light", "dark"] as const)("pins every %s semantic value to palette A", (theme) => {
    const expected = EXPECTED[theme];
    const actual = Object.fromEntries(
      Object.keys(expected).map((name) => [name, canonical(token(theme, name))]),
    );
    const want = Object.fromEntries(
      Object.entries(expected).map(([name, value]) => [name, canonical(value)]),
    );
    expect(actual).toEqual(want);
  });

  it("declares no semantic token in both a theme block and the shared block", () => {
    const shared = new Set(SHARED.flatMap((m) => [...m.keys()]));
    const themed = [...ROOT, ...DARK].flatMap((m) => [...m.keys()]);
    expect(themed.filter((name) => shared.has(name))).toEqual([]);
  });

  it("gives every Tailwind color, radius and shadow utility a declared token", () => {
    const theme = merged(THEME_INLINE);
    for (const [name, value] of theme) {
      for (const t of ["light", "dark"] as const) {
        expect(canonical(resolve(t, value)), `${name} in ${t}`).not.toBe("");
      }
    }
    expect(theme.get("--color-link")).toBe("var(--link)");
    expect(theme.get("--shadow-card")).toBe("var(--card-shadow)");
  });
});

// Tailwind writes a shadow utility as `--tw-shadow` and composes it with any ring into one
// `box-shadow` list, in which `none` is not a valid item: the whole list, ring included, is dropped.
async function compileUtilities(classes: readonly string[]): Promise<string> {
  const { compile } = await import("tailwindcss");
  const modules = join(process.cwd(), "node_modules");
  const loadStylesheet = async (id: string, base: string) => {
    const path =
      id === "tailwindcss"
        ? join(modules, "tailwindcss/index.css")
        : id === "tw-animate-css"
          ? join(modules, "tw-animate-css/dist/tw-animate.css")
          : resolvePath(base, id);
    return { path, base: dirname(path), content: readFileSync(path, "utf8") };
  };
  const compiler = await compile(css, {
    base: join(process.cwd(), "src/styles"),
    loadStylesheet,
  });
  return compiler.build([...classes]);
}

describe("shadow tokens", () => {
  it("compose with a ring in both themes, so a shadowed element keeps its focus ring", async () => {
    const built = await compileUtilities(["shadow-card", "ring-2"]);
    const shadows = [...built.matchAll(/--tw-shadow:\s*var\((--[a-z0-9-]+)\);/g)].map(
      (m) => m[1] ?? "",
    );
    expect(shadows).toEqual(["--card-shadow"]);
    expect(built).toContain("var(--tw-ring-shadow), var(--tw-shadow)");
    for (const theme of ["light", "dark"] as const) {
      expect(token(theme, "--card-shadow"), `--card-shadow in ${theme}`).not.toMatch(/\bnone\b/);
    }
  });
});

describe("opening and closing animations", () => {
  it("move and fade without a filter, which crashes WebKit's page", async () => {
    const built = await compileUtilities(["animate-in", "animate-out"]);
    for (const name of ["enter", "exit"]) {
      // The last block of a name is the one a browser plays.
      const played = built.split(`@keyframes ${name} {`).at(-1)?.split("\n}")[0] ?? "";
      expect(played, name).toContain(`var(--tw-${name}-scale`);
      expect(played, name).not.toMatch(/filter|blur/);
    }
  });
});

describe("dark variant", () => {
  it("applies a dark: utility under the .dark class, never the system colour scheme", async () => {
    const built = await compileUtilities(["dark:bg-destructive"]);
    const at = built.indexOf(".dark\\:bg-destructive");
    const rule = built.slice(at, built.indexOf("}", at) + 1).replace(/\s+/g, " ");

    expect(rule).toBe(
      ".dark\\:bg-destructive { &:where(.dark, .dark *) { background-color: var(--destructive); }",
    );
  });
});

const SONNER = leafBlocks(
  [...document.querySelectorAll("style")].map((style) => style.textContent).join("\n"),
);

// The browser's cascade: sonner's greys, its theme's colours, then the overrides of globals.css,
// which win over the later sonner stylesheet only through the `:root` in front.
function noticeColour(theme: Theme, name: string): string {
  const declared = merged([
    THEMES[theme],
    ...topLevel(":where([data-sonner-toaster])", SONNER),
    ...topLevel(`[data-sonner-toaster][data-theme=${theme}]`, SONNER),
    ...topLevel(`:root [data-sonner-toaster][data-theme="${theme}"]`),
  ]);
  return resolve(theme, `var(${name})`, declared);
}

// A notice's description inherits its text colour; every kind's action button is the plain
// notice's colours swapped.
const NOTICE_PARTS = [
  ["success notice", "--success-text", "--success-bg"],
  ["error notice", "--error-text", "--error-bg"],
  ["warning notice", "--warning-text", "--warning-bg"],
  ["info notice", "--info-text", "--info-bg"],
  ["plain notice", "--normal-text", "--normal-bg"],
  ["notice action button", "--normal-bg", "--normal-text"],
] as const;

describe("notice colours", () => {
  it.each(THEME_NAMES.flatMap((theme) => NOTICE_PARTS.map((part) => [theme, ...part] as const)))(
    "read the %s %s at 4.5:1",
    (theme, part, text, fill) => {
      expectContrast(
        `${theme} ${part}`,
        noticeColour(theme, text),
        flatten([rgba(noticeColour(theme, fill))]),
        TEXT,
      );
    },
  );
});

function bodyOf(selector: string): string {
  return leafBlocks(css).find(({ path }) => path.join(" ") === selector)?.body ?? "";
}

describe("what stands at the screen's foot", () => {
  it("sets the notices in the app's own face, over sonner's", () => {
    expect(bodyOf(":root [data-sonner-toaster]")).toContain("font-family: var(--font-sans);");
  });

  it("keeps a control the keyboard reaches clear of the tab bar, which stops growing", () => {
    expect(bodyOf("html")).toContain("scroll-padding-bottom: var(--toast-bottom);");
    expect(css).toContain("--tab-bar-height: min(3.5rem, 68px);");
  });
});

// The retired names: the amber identity, sand and warm-neutral ramps, the old aliases, the
// old card shadow and the chart colours. The status raws `--raw-amber-400/600/700` stay.
const RETIRED: readonly RegExp[] = [
  /^--raw-amber-(500|fg)$/,
  /^--raw-sand-/,
  /^--raw-neutral-/,
  /^--(color-)?(fg-subtle|border-strong|card-2|bg-elev|primary-soft|primary-line)$/,
  /^--shadow(-cd)?$/,
  /^--(color-)?chart-\d+$/,
];

describe("retired tokens", () => {
  it("declares none of them in any block of the stylesheet", () => {
    const declared = [...css.matchAll(/(--[a-z0-9-]+)\s*:/g)].map((m) => m[1] ?? "");
    expect(declared.filter((name) => RETIRED.some((retired) => retired.test(name)))).toEqual([]);
  });
});

function srgbHex(literal: string): string {
  const channels = /oklch\(([^)]*)\)/.exec(literal)?.[1] ?? "";
  return `#${encodedSrgb(channels)
    .map((x) =>
      Math.round(x * 255)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

const EXPECTED_FALLBACKS: Record<string, string> = {
  "--raw-white": "#ffffff",
  "--raw-zinc-50": "#fafafa",
  "--raw-zinc-100": "#f4f4f5",
  "--raw-zinc-800": "#27272a",
  "--raw-zinc-900": "#18181b",
  "--raw-zinc-950": "#09090b",
};

const SURFACE_TOKENS = [
  "--background",
  "--card",
  "--popover",
  "--secondary",
  "--muted",
  "--accent",
  "--sidebar",
] as const;

describe("oklch surface fallbacks", () => {
  it("pins the sRGB hex of every surface raw", () => {
    expect(Object.fromEntries(merged(FALLBACK))).toEqual(EXPECTED_FALLBACKS);
  });

  it("matches each pinned hex to the conversion of its oklch raw", () => {
    for (const [raw, hex] of Object.entries(EXPECTED_FALLBACKS)) {
      expect(srgbHex(THEMES.light.get(raw) ?? ""), raw).toBe(hex);
    }
  });

  it.each(["light", "dark"] as const)("covers every surface token in %s", (theme) => {
    const uncovered = SURFACE_TOKENS.map((name) => rawOf(theme, name)).filter(
      (raw) => !(raw in EXPECTED_FALLBACKS),
    );
    expect(uncovered).toEqual([]);
  });
});
