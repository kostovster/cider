import { readFileSync } from "node:fs";
import { join } from "node:path";

import { expect } from "vitest";

export const css = readFileSync(join(process.cwd(), "src/styles/globals.css"), "utf8");

type Block = { readonly path: readonly string[]; readonly body: string };

export function leafBlocks(source: string): Block[] {
  const text = source.replace(/\/\*[\s\S]*?\*\//g, "");
  const blocks: Block[] = [];
  const stack: { prelude: string; start: number; nested: boolean }[] = [];
  let preludeStart = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "{") {
      const parent = stack[stack.length - 1];
      if (parent) parent.nested = true;
      stack.push({ prelude: text.slice(preludeStart, i).trim(), start: i + 1, nested: false });
      preludeStart = i + 1;
    } else if (ch === "}") {
      const open = stack.pop();
      if (!open) throw new Error("unbalanced braces in the stylesheet");
      if (!open.nested) {
        const path = [...stack.map((s) => s.prelude), open.prelude].map((p) =>
          p.replace(/\s+/g, " "),
        );
        blocks.push({ path, body: text.slice(open.start, i) });
      }
      preludeStart = i + 1;
    } else if (ch === ";") {
      preludeStart = i + 1;
    }
  }
  return blocks;
}

function declarations(body: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const m of body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+)(?:;|$)/g)) {
    out.set(m[1] ?? "", (m[2] ?? "").replace(/\s+/g, " ").trim());
  }
  return out;
}

const BLOCKS = leafBlocks(css);
export const topLevel = (selector: string, blocks: readonly Block[] = BLOCKS) =>
  blocks
    .filter((b) => b.path.length === 1 && b.path[0] === selector)
    .map((b) => declarations(b.body));
export const ROOT = topLevel(":root");
export const DARK = topLevel(".dark");
export const SHARED = topLevel(":root, .dark");
export const THEME_INLINE = topLevel("@theme inline");
export const FALLBACK = BLOCKS.filter(
  (b) => b.path[0] === "@supports not (color: oklch(1 0 0))" && b.path[1] === ":root",
).map((b) => declarations(b.body));

export function merged(maps: readonly Map<string, string>[]): Map<string, string> {
  return new Map(maps.flatMap((m) => [...m]));
}

export const THEMES = {
  light: merged([...ROOT, ...SHARED]),
  dark: merged([...ROOT, ...SHARED, ...DARK]),
} as const;
export type Theme = keyof typeof THEMES;

export function resolve(
  theme: Theme,
  value: string,
  declared: ReadonlyMap<string, string> = THEMES[theme],
  seen: readonly string[] = [],
): string {
  return value.replace(/var\((--[a-z0-9-]+)\)/g, (_, name: string) => {
    expect(seen, `${theme}: ${name} refers to itself`).not.toContain(name);
    const next = declared.get(name);
    expect(next, `${theme}: ${name} is declared`).toBeDefined();
    return resolve(theme, next ?? "", declared, [...seen, name]);
  });
}

export function token(theme: Theme, name: string): string {
  return resolve(theme, `var(${name})`);
}

export function rawOf(theme: Theme, name: string): string {
  const value = THEMES[theme].get(name) ?? "";
  const next = /^var\((--[a-z0-9-]+)\)$/.exec(value)?.[1];
  return next === undefined ? name : rawOf(theme, next);
}

export function number(text: string): number {
  return text.endsWith("%") ? Number(text.slice(0, -1)) / 100 : Number(text);
}

// oklch channels ("L C H") → encoded sRGB (0–1).
export function encodedSrgb(channels: string): [number, number, number] {
  const [l = 0, c = 0, h = 0] = channels.trim().split(/\s+/).map(number);
  const a = c * Math.cos((h * Math.PI) / 180);
  const b = c * Math.sin((h * Math.PI) / 180);
  const l3 = (l + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m3 = (l - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s3 = (l - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const encode = (x: number) => {
    const v = Math.min(1, Math.max(0, x));
    return v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
  };
  return [
    encode(4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3),
    encode(-1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3),
    encode(-0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3),
  ];
}
