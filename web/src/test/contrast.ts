import { expect } from "vitest";

import {
  encodedSrgb,
  merged,
  number,
  resolve,
  THEME_INLINE,
  token,
  type Theme,
} from "@/test/palette";

export const TEXT = 4.5;
export const NON_TEXT = 3;
export const THEME_NAMES = ["light", "dark"] as const;

export type Layer = readonly string[] | string;

export function classesOf(element: Element | null | undefined): string[] {
  expect(element, "the element is rendered").toBeTruthy();
  return (element?.getAttribute("class") ?? "").split(/\s+/).filter(Boolean);
}

export function surfaceOf(element: Element | null | undefined): Layer[] {
  const layers: Layer[] = [];
  for (let e = element?.parentElement; e; e = e.parentElement) layers.push(classesOf(e));
  return [...layers, "--background"];
}

export type Rgba = readonly [r: number, g: number, b: number, a: number];

export function rgba(value: string): Rgba {
  const v = value.trim();
  if (v === "transparent") return [0, 0, 0, 0];
  const mix = /^color-mix\(in srgb, (.+) ([\d.]+)%, transparent\)$/.exec(v);
  if (mix) {
    const [r, g, b, a] = rgba(mix[1] ?? "");
    return [r, g, b, (a * Number(mix[2])) / 100];
  }
  const shortHex = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/i.exec(v);
  if (shortHex) {
    const [, r = "", g = "", b = ""] = shortHex;
    return rgba(`#${r}${r}${g}${g}${b}${b}`);
  }
  const hsl = /^hsl\(([\d.]+), ([\d.]+)%, ([\d.]+)%\)$/.exec(v);
  if (hsl) {
    const [h = 0, s = 0, l = 0] = [Number(hsl[1]), Number(hsl[2]) / 100, Number(hsl[3]) / 100];
    const channel = (n: number) => {
      const k = (n + h / 30) % 12;
      return l - s * Math.min(l, 1 - l) * Math.max(-1, Math.min(k - 3, 9 - k, 1));
    };
    return [channel(0), channel(8), channel(4), 1];
  }
  const hex = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(v);
  if (hex) {
    const [r = 0, g = 0, b = 0] = [hex[1], hex[2], hex[3]].map((x) => parseInt(x ?? "", 16) / 255);
    return [r, g, b, 1];
  }
  const oklch = /^oklch\(([^)]*)\)$/.exec(v);
  if (oklch) {
    const [channels = "", alpha] = (oklch[1] ?? "").split("/");
    const [r = 0, g = 0, b = 0] = encodedSrgb(channels);
    return [r, g, b, alpha === undefined ? 1 : number(alpha.trim())];
  }
  throw new Error(`not a colour: ${v}`);
}

export function flatten(layers: readonly Rgba[]): Rgba {
  const bottom = layers[layers.length - 1];
  expect(bottom?.[3], "the bottom layer is opaque").toBe(1);
  // Encoded-sRGB compositing, the way a browser paints layered fills.
  return layers
    .slice(0, -1)
    .reduceRight<Rgba>(
      (under, [r, g, b, a]) => [
        r * a + under[0] * (1 - a),
        g * a + under[1] * (1 - a),
        b * a + under[2] * (1 - a),
        1,
      ],
      bottom ?? [0, 0, 0, 1],
    );
}

function luminance([r, g, b]: Rgba): number {
  const linear = (v: number) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
}

export function ratio(a: Rgba, b: Rgba): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
}

const UTILITIES = merged(THEME_INLINE);
const NAMED_COLOURS: Record<string, string> = {
  white: "#ffffff",
  black: "#000000",
  transparent: "transparent",
};

function utilityColour(theme: Theme, value: string): string | undefined {
  const [name = "", opacity] = value.split("/");
  let colour: string | undefined;
  if (name.startsWith("[")) {
    const inner = name.slice(1, -1).replace(/_/g, " ");
    colour = /^(oklch\(|#)/.test(inner) ? inner : undefined;
  } else if (name in NAMED_COLOURS) {
    colour = NAMED_COLOURS[name];
  } else {
    const declared = UTILITIES.get(`--color-${name}`);
    colour = declared === undefined ? undefined : resolve(theme, declared);
  }
  if (colour === undefined || opacity === undefined) return colour;
  return `color-mix(in srgb, ${colour} ${opacity}%, transparent)`;
}

export const REST = [""];
export const HOVER = ["", "hover:"];
export const FOCUS = ["", "focus:"];
export const FOCUS_VISIBLE = ["", "focus-visible:"];
export const CHECKED = ["", "data-[state=checked]:"];
export const UNCHECKED = ["", "data-[state=unchecked]:"];
export const HIGHLIGHTED = ["", "data-[selected=true]:"];
export const SELECTED_ROW = ["", "data-[state=selected]:"];
export const EXPANDED_ROW = ["", "has-aria-expanded:"];
export const AT_REST_AND_HOVERED = [
  ["at rest", REST],
  ["hovered", HOVER],
] as const;

export function stateColour(
  theme: Theme,
  classes: readonly string[],
  utility: string,
  variants: readonly string[],
): string | undefined {
  for (const variant of [...variants].reverse()) {
    const prefix = `${variant}${utility}-`;
    const colours = classes
      .filter((c) => c.startsWith(prefix))
      .map((c) => utilityColour(theme, c.slice(prefix.length)))
      .filter((c) => c !== undefined);
    if (colours.length > 0) return colours[colours.length - 1];
  }
  return undefined;
}

export function descendantText(
  theme: Theme,
  classes: readonly string[],
  textClass: string,
  variants: readonly string[],
): string | undefined {
  const own = utilityColour(theme, textClass.slice("text-".length));
  const scoped = variants.map((variant) => `${variant}[&_.${textClass}]:`);
  return stateColour(theme, classes, "text", scoped) ?? own;
}

export function fill(
  theme: Theme,
  layers: readonly Layer[],
  variants: readonly string[] = REST,
): Rgba {
  return flatten(
    layers.map((layer) =>
      typeof layer === "string"
        ? rgba(token(theme, layer))
        : rgba(stateColour(theme, layer, "bg", variants) ?? "transparent"),
    ),
  );
}

export function expectContrast(
  what: string,
  colour: string | undefined,
  under: Rgba,
  floor: number,
): void {
  expect(colour, `${what}: a colour class`).toBeDefined();
  const measured = ratio(flatten([rgba(colour ?? ""), under]), under);
  expect
    .soft(measured, `${what}: ${measured.toFixed(2)}:1, needs ${floor}:1`)
    .toBeGreaterThanOrEqual(floor);
}

export function expectText(
  what: string,
  classes: readonly string[],
  under: readonly Layer[],
  { variants = REST, floor = TEXT }: { variants?: readonly string[]; floor?: number } = {},
): void {
  for (const theme of THEME_NAMES) {
    expectContrast(
      `${theme} ${what}`,
      stateColour(theme, classes, "text", variants),
      fill(theme, [classes, ...under], variants),
      floor,
    );
  }
}

export function expectCaption(
  what: string,
  row: readonly string[],
  caption: string,
  under: readonly Layer[],
  variants: readonly string[],
): void {
  for (const theme of THEME_NAMES) {
    expectContrast(
      `${theme} ${what}, ${caption}`,
      descendantText(theme, row, caption, variants),
      fill(theme, [row, ...under], variants),
      TEXT,
    );
  }
}

export function expectMark(
  what: string,
  mark: readonly string[],
  under: readonly Layer[],
  floor = NON_TEXT,
): void {
  for (const theme of THEME_NAMES) {
    expectContrast(
      `${theme} ${what}`,
      stateColour(theme, mark, "bg", REST),
      fill(theme, under),
      floor,
    );
  }
}

export function expectStateCue(
  what: string,
  on: { classes: readonly string[]; variants: readonly string[] },
  off: { classes: readonly string[]; variants: readonly string[] },
  under: readonly Layer[],
): void {
  for (const theme of THEME_NAMES) {
    const onFill = fill(theme, [on.classes, ...under], on.variants);
    const offFill = fill(theme, [off.classes, ...under], off.variants);
    const onText = stateColour(theme, on.classes, "text", on.variants) ?? "transparent";
    const offText = stateColour(theme, off.classes, "text", off.variants) ?? "transparent";
    const textCue = ratio(flatten([rgba(onText), onFill]), flatten([rgba(offText), offFill]));
    const cue = Math.max(ratio(onFill, offFill), textCue);
    expect
      .soft(cue, `${theme} ${what}: selected against unselected ${cue.toFixed(2)}:1, needs 3:1`)
      .toBeGreaterThanOrEqual(NON_TEXT);
  }
}

export { token };
