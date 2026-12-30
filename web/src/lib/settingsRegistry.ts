/**
 * The searchable settings: every settings group plus the key
 * settings inside them, each landing on its group's anchor. The ⌘K palette's
 * Settings group reads only this list, so a setting nobody can find is one
 * missing here. `SettingsGroup` accepts only an anchor listed here.
 */
import { foldName, nameQuery, type NameQuery } from "@/lib/names";
import { settingsSection, type AnchorOf, type SettingsSectionId } from "@/lib/settingsSections";

/** One searchable setting; its anchor is one of its page's. */
export type SettingsEntry = {
  [P in SettingsSectionId]: {
    id: string;
    label: string;
    description?: string;
    page: P;
    anchor: AnchorOf<P>;
    keywords: readonly string[];
  };
}[SettingsSectionId];

export const SETTINGS_REGISTRY = [
  {
    id: "sources.indexers",
    label: "Indexers",
    page: "sources",
    anchor: "indexers",
    keywords: ["torznab", "newznab", "tracker", "prowlarr", "jackett", "release search"],
  },
  {
    id: "sources.add-indexer",
    label: "Add an indexer",
    page: "sources",
    anchor: "indexers",
    keywords: ["new indexer", "tracker", "torznab", "newznab"],
  },
  {
    id: "sources.soulseek",
    label: "Soulseek",
    page: "sources",
    anchor: "soulseek",
    keywords: ["slskd", "music", "peer to peer"],
  },
  {
    id: "downloading.download-clients",
    label: "Download clients",
    page: "downloading",
    anchor: "download-clients",
    keywords: ["qbittorrent", "sabnzbd", "nzbget", "usenet", "slskd", "soulseek", "torrent client"],
  },
  {
    id: "downloading.add-download-client",
    label: "Add a download client",
    page: "downloading",
    anchor: "download-clients",
    keywords: ["new client", "qbittorrent", "sabnzbd", "nzbget", "slskd"],
  },
  {
    id: "downloading.path-mappings",
    label: "Remote path mappings",
    page: "downloading",
    anchor: "download-clients",
    keywords: ["path mapping", "docker", "remote path", "container path"],
  },
  {
    id: "downloading.after-download",
    label: "After download",
    page: "downloading",
    anchor: "after-download",
    keywords: ["seed", "torrent cleanup"],
  },
  {
    id: "downloading.unmonitor-at-cutoff",
    label: "Stop searching once upgrades are done",
    page: "downloading",
    anchor: "after-download",
    keywords: ["unmonitor", "cutoff", "monitored", "quality cutoff", "upgrade", "done"],
  },
  {
    id: "downloading.apply-cutoff",
    label: "Apply to titles already done",
    page: "downloading",
    anchor: "after-download",
    keywords: [
      "unmonitor",
      "cutoff",
      "apply now",
      "apply to library",
      "stop watching",
      "quality cutoff",
      "sweep",
    ],
  },
  {
    id: "downloading.remove-failed",
    label: "Remove failed downloads from the client",
    page: "downloading",
    anchor: "after-download",
    keywords: ["stalled", "dead torrent", "delete torrent", "reconcile"],
  },
  {
    id: "downloading.blocklist",
    label: "Blocklist",
    page: "downloading",
    anchor: "blocklist-summary",
    keywords: ["blocked releases", "banned", "unblock", "failed releases"],
  },
  {
    id: "library.root-folders",
    label: "Root folders",
    page: "library",
    anchor: "root-folders",
    keywords: ["library path", "media folder", "storage", "disk"],
  },
  {
    id: "library.library-scan",
    label: "Library scan",
    page: "library",
    anchor: "library-scan",
    keywords: ["scan for existing media", "import existing", "adopt", "rescan"],
  },
  {
    id: "library.tidy-music-folders",
    label: "Tidy up music folders",
    page: "library",
    anchor: "library-scan",
    keywords: ["rename songs", "move albums", "album folder", "file names", "organise", "organize"],
  },
  {
    id: "library.names-in-songs",
    label: "Write names into songs",
    page: "library",
    anchor: "library-scan",
    keywords: ["tags", "metadata", "artist", "musicbrainz", "plex", "id3"],
  },
  {
    id: "library.subtitles",
    label: "Subtitles",
    page: "library",
    anchor: "subtitles",
    keywords: ["srt", "translate", "translation", "captions", "language", "whisper", "ffmpeg"],
  },
  {
    id: "library.subtitles-models",
    label: "Subtitle models",
    page: "library",
    anchor: "subtitles",
    keywords: ["llm", "api key", "openai"],
  },
  {
    id: "library.browse-roots",
    label: "Browse roots",
    page: "library",
    anchor: "browse-roots",
    keywords: ["file browser", "folder picker", "paths"],
  },
  {
    id: "library.cleanup",
    label: "Watched-media cleanup",
    page: "library",
    anchor: "cleanup",
    keywords: ["watched", "disk space", "reclaim", "plex"],
  },
  {
    id: "library.cleanup-mode",
    label: "Cleanup mode",
    page: "library",
    anchor: "cleanup",
    keywords: ["report only", "delete watched", "plex"],
  },
  {
    id: "library.cleanup-schedule",
    label: "Cleanup schedule",
    page: "library",
    anchor: "cleanup",
    keywords: ["run time", "hours after watch", "accounts that count", "plex"],
  },
  {
    id: "plex.plex-server",
    label: "Plex server",
    page: "plex",
    anchor: "plex-server",
    keywords: ["media server", "server url", "library refresh"],
  },
  {
    id: "plex.plex-token",
    label: "Plex token",
    page: "plex",
    anchor: "plex-server",
    keywords: ["x-plex-token", "plex auth"],
  },
  {
    id: "plex.plex-sections",
    label: "Plex library sections",
    page: "plex",
    anchor: "plex-server",
    keywords: ["movies section", "series section", "music section"],
  },
  {
    id: "plex.plex-genres-covers",
    label: "Genres and sharper covers",
    page: "plex",
    anchor: "plex-server",
    keywords: ["plex", "album genres", "styles", "album art", "artwork", "music"],
  },
  {
    id: "plex.jellyfin-server",
    label: "Jellyfin server",
    page: "plex",
    anchor: "jellyfin-server",
    keywords: ["media server", "server url", "library refresh"],
  },
  {
    id: "plex.jellyfin-api-key",
    label: "Jellyfin API key",
    page: "plex",
    anchor: "jellyfin-server",
    keywords: ["jellyfin auth", "dashboard api keys"],
  },
  {
    id: "plex.metadata",
    label: "Metadata",
    page: "plex",
    anchor: "metadata",
    keywords: ["tmdb", "musicbrainz", "providers"],
  },
  {
    id: "plex.tmdb-key",
    label: "TMDB API key",
    page: "plex",
    anchor: "metadata",
    keywords: ["themoviedb", "movies", "series", "token"],
  },
  {
    id: "plex.region",
    label: "TMDB region",
    page: "plex",
    anchor: "metadata",
    keywords: ["country", "locale", "release dates", "certification"],
  },
  {
    id: "plex.musicbrainz-contact",
    label: "MusicBrainz contact email",
    page: "plex",
    anchor: "metadata",
    keywords: ["user agent", "music", "email"],
  },
  {
    id: "quality.quality-profiles",
    label: "Quality profiles",
    page: "quality",
    anchor: "quality-profiles",
    keywords: ["resolution", "1080p", "2160p", "4k", "cutoff", "upgrade", "flac"],
  },
  {
    id: "quality.metadata-profiles",
    label: "Album types",
    page: "quality",
    anchor: "metadata-profiles",
    keywords: ["metadata profile", "release types", "album", "single", "compilation", "music"],
  },
  {
    id: "access.users",
    label: "Users",
    page: "access",
    anchor: "users",
    keywords: ["accounts", "requesters", "operators", "new user"],
  },
  {
    id: "access.auto-approve",
    label: "Auto-approve requests",
    page: "access",
    anchor: "users",
    keywords: ["approve", "request portal"],
  },
  {
    id: "access.api-keys",
    label: "API keys",
    page: "access",
    anchor: "users",
    keywords: ["x-api-key", "headless", "revoke key", "token"],
  },
  {
    id: "network.local-network",
    label: "Allow local-network addresses",
    page: "network",
    anchor: "local-network",
    keywords: ["private address", "lan", "localhost", "webhooks", "egress"],
  },
  {
    id: "network.diagnostics",
    label: "Diagnostics",
    page: "network",
    anchor: "diagnostics",
    keywords: ["advanced", "security status"],
  },
  {
    id: "network.api-key-secret",
    label: "API-key signing secret",
    page: "network",
    anchor: "diagnostics",
    keywords: ["pepper"],
  },
  {
    id: "account.profile",
    label: "Profile",
    page: "account",
    anchor: "profile",
    keywords: ["username", "role"],
  },
  {
    id: "account.password",
    label: "Change password",
    page: "account",
    anchor: "password",
    keywords: ["sign in", "login", "credentials"],
  },
  {
    id: "account.appearance",
    label: "Theme",
    page: "account",
    anchor: "appearance",
    keywords: ["appearance", "dark mode", "light mode"],
  },
  {
    id: "account.sessions",
    label: "Sessions",
    page: "account",
    anchor: "sessions",
    keywords: ["sign out", "log out", "devices", "signed in"],
  },
] as const satisfies readonly SettingsEntry[];

export type SettingsAnchor = (typeof SETTINGS_REGISTRY)[number]["anchor"];

export function settingsPageLabel(e: SettingsEntry): string {
  return settingsSection(e.page).label;
}

const MIN_SETTINGS_QUERY = 2;

interface TypedWords {
  readonly query: NameQuery;
  readonly needle: string;
}

function rank(e: SettingsEntry, { query, needle }: TypedWords): number | null {
  const label = foldName(e.label);
  if (label.startsWith(needle)) {
    return 0;
  }
  if (label.split(" ").some((word) => word.startsWith(needle))) {
    return 1;
  }
  if (label.includes(needle)) {
    return 2;
  }
  const words = [e.label, ...e.keywords, settingsPageLabel(e)].join(" ");
  return query.match({ title: words }) === null ? null : 3;
}

/**
 * The settings `typed` names in their label, keywords and page label together, compared as
 * names are (`nameQuery`), ranked label prefix, label word prefix, label substring, then any
 * other match; ties keep registry order.
 */
export function searchSettings(typed: string, limit = Infinity): SettingsEntry[] {
  const needle = foldName(typed);
  const query = nameQuery(typed);
  if (query === null || needle.length < MIN_SETTINGS_QUERY) {
    return [];
  }
  return SETTINGS_REGISTRY.flatMap((entry) => {
    const r = rank(entry, { query, needle });
    return r === null ? [] : [{ entry, r }];
  })
    .sort((a, b) => a.r - b.r)
    .slice(0, limit)
    .map(({ entry }) => entry);
}
