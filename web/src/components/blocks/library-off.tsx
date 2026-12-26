import { Link } from "react-router";

import type { LibraryMediaView, MissingSetting } from "@/lib/api";
import { SETTING_NAMES, SETTING_ROUTE } from "@/lib/attention";
import { MEDIA } from "@/lib/libraryMedia";
import { cn } from "@/lib/utils";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { PageHeader } from "@/components/primitives/page-header";
import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";

const NEEDS = {
  movies: {
    title: "Movies need a TMDB key",
    description: "It's free.",
    setting: "tmdb_api_key",
  },
  tv: {
    title: "Series need a TMDB key",
    description: "It's free.",
    setting: "tmdb_api_key",
  },
  music: {
    title: "Music needs a contact email",
    description: "MusicBrainz asks every app for one.",
    setting: "musicbrainz_user_agent",
  },
} as const satisfies Record<
  LibraryMediaView,
  { title: string; description: string; setting: MissingSetting }
>;

/** What a library that is off needs, and the link to its field; `onLeave` runs as it is followed. */
export function LibraryOff({ media, onLeave }: { media: LibraryMediaView; onLeave?: () => void }) {
  const { title, description, setting } = NEEDS[media];
  return (
    <EmptyState
      icon={MEDIA[media].icon}
      variant="first-run"
      title={title}
      description={description}
      action={
        <Button asChild className={cn(WRAPPING_ACTION, "max-lg:px-4")}>
          <Link to={SETTING_ROUTE} onClick={onLeave}>
            {SETTING_NAMES[setting].action}
          </Link>
        </Button>
      }
    />
  );
}

/** A library's page while the library is off: its title and what it needs. */
export function LibraryOffPage({ media }: { media: LibraryMediaView }) {
  return (
    <ContentContainer>
      <PageHeader title={MEDIA[media].label} />
      <div className="mt-4 lg:mt-6">
        <LibraryOff media={media} />
      </div>
    </ContentContainer>
  );
}
