import {
  RestartBanner,
  RestartLock,
  RestartWaitProvider,
} from "@/components/blocks/restart-banner";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { JellyfinRow } from "@/routes/admin/settings/JellyfinCard";
import { MetadataCard } from "@/routes/admin/settings/MetadataCard";
import { PlexRow } from "@/routes/admin/settings/PlexCard";

/**
 * Settings › Media servers: Plex and Jellyfin as rows of one card, then the
 * metadata sources, each row's fields opening in place. A save here restarts
 * cider; the page waits, locked, until it is back.
 */
export function PlexCleanup() {
  return (
    <RestartWaitProvider>
      <div className="flex flex-col gap-6">
        <RestartBanner />
        <RestartLock className="flex flex-col gap-6 lg:gap-8">
          <div className={SETTINGS_CARD}>
            <PlexRow />
            <JellyfinRow anchored />
          </div>
          <MetadataCard />
        </RestartLock>
      </div>
    </RestartWaitProvider>
  );
}
