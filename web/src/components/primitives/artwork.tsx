import { useState } from "react";
import { Disc3, Film, MicVocal, Tv, type LucideIcon } from "lucide-react";

import { tmdbImage, type TmdbImageSize } from "@/lib/tmdbImage";
import { cn } from "@/lib/utils";

/** A title's artwork: a movie or series poster, an album cover or a round artist image, else its fallback. */
export interface Thumb {
  readonly shape: "poster" | "cover" | "round";
  readonly src: string | null;
  readonly alt: string;
  readonly fallback: Glyph | { readonly initials: string };
}

type Glyph = "film" | "tv" | "disc" | "mic";

const GLYPHS: Readonly<Record<Glyph, LucideIcon>> = {
  film: Film,
  tv: Tv,
  disc: Disc3,
  mic: MicVocal,
};

interface ArtworkProps {
  thumb: Thumb;
  size: TmdbImageSize;
  lazy: boolean;
  className: string;
  glyphClassName: string;
}

/** The image, or the fallback tile (its glyph or the initials) when it has none or fails to load. */
export function Artwork({ thumb, size, lazy, className, glyphClassName }: ArtworkProps) {
  const [failed, setFailed] = useState(false);
  if (thumb.src !== null && !failed) {
    return (
      <img
        src={tmdbImage(thumb.src, size)}
        alt={thumb.alt}
        {...(lazy ? { loading: "lazy" as const } : {})}
        onError={() => setFailed(true)}
        className={cn(className, "object-cover")}
      />
    );
  }
  return (
    <span aria-hidden className={cn(className, "grid place-items-center")}>
      {typeof thumb.fallback === "string" ? (
        <FallbackGlyph glyph={thumb.fallback} className={glyphClassName} />
      ) : (
        thumb.fallback.initials
      )}
    </span>
  );
}

function FallbackGlyph({ glyph, className }: { glyph: Glyph; className: string }) {
  const Icon = GLYPHS[glyph];
  return <Icon className={cn("text-muted-foreground", className)} />;
}
