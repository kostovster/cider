import type { Thumb } from "@/components/primitives/artwork";

const KIND_THUMB = {
  movie: { shape: "poster", fallback: "film" },
  series: { shape: "poster", fallback: "tv" },
  album: { shape: "cover", fallback: "disc" },
  artist: { shape: "round", fallback: "mic" },
} as const satisfies Record<string, Pick<Thumb, "shape" | "fallback">>;

/** A decorative thumb for a title of `kind`: its image, else the kind's glyph. */
export function kindThumb(kind: keyof typeof KIND_THUMB, src: string | null): Thumb {
  return { ...KIND_THUMB[kind], src, alt: "" };
}
