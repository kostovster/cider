import {
  Download,
  HardDrive,
  Rss,
  ShieldCheck,
  SlidersHorizontal,
  Tv,
  UserRound,
  Users,
  type LucideIcon,
} from "lucide-react";

import { ADMIN_HOME } from "@/lib/pages";

export type SettingsSectionId =
  "account" | "sources" | "downloading" | "library" | "plex" | "quality" | "access" | "network";

export interface SettingsSection {
  readonly id: SettingsSectionId;
  readonly label: string;
  readonly path: string;
  readonly icon: LucideIcon;
}

export const SETTINGS_ROOT = `${ADMIN_HOME}/settings`;

/** Account first, then the seven goal sections, in the order the navigation lists them. */
export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  { id: "account", label: "Account", path: `${SETTINGS_ROOT}/account`, icon: UserRound },
  { id: "sources", label: "Sources", path: `${SETTINGS_ROOT}/sources`, icon: Rss },
  { id: "downloading", label: "Downloading", path: `${SETTINGS_ROOT}/downloading`, icon: Download },
  { id: "library", label: "Library", path: `${SETTINGS_ROOT}/library`, icon: HardDrive },
  { id: "plex", label: "Media servers", path: `${SETTINGS_ROOT}/plex`, icon: Tv },
  {
    id: "quality",
    label: "Quality",
    path: `${SETTINGS_ROOT}/quality`,
    icon: SlidersHorizontal,
  },
  { id: "access", label: "Access", path: `${SETTINGS_ROOT}/access`, icon: Users },
  { id: "network", label: "Network", path: `${SETTINGS_ROOT}/network`, icon: ShieldCheck },
];

export function settingsSection(id: SettingsSectionId): SettingsSection {
  const section = SETTINGS_SECTIONS.find((candidate) => candidate.id === id);
  if (section === undefined) {
    throw new Error(`Unknown settings section: ${id}`);
  }
  return section;
}

/** Where a settings path sits: the index, or a section, on its own page or one below it. */
export type SettingsPlace =
  | { readonly kind: "index" }
  | { readonly kind: "section"; readonly section: SettingsSection; readonly ownPage: boolean };

/** The blocklist: a page below Downloading, reachable from it but not in the nav. */
export const BLOCKLIST_PATH = `${SETTINGS_ROOT}/blocklist`;

function isAtOrBelow(pathname: string, path: string): boolean {
  return pathname === path || pathname.startsWith(`${path}/`);
}

/** The place of a normalized path under `/admin/settings`; any other path throws. */
export function settingsPlaceFor(pathname: string): SettingsPlace {
  if (!isAtOrBelow(pathname, SETTINGS_ROOT)) {
    throw new Error(`Not a settings path: ${pathname}`);
  }
  const owner = isAtOrBelow(pathname, BLOCKLIST_PATH) ? "downloading" : undefined;
  const section = SETTINGS_SECTIONS.find(
    (candidate) => candidate.id === owner || isAtOrBelow(pathname, candidate.path),
  );
  return section === undefined
    ? { kind: "index" }
    : { kind: "section", section, ownPage: pathname === section.path };
}

/** Each page's frozen group anchors: its deep links, search entries and guard ids. */
export const SECTION_ANCHORS = {
  account: ["profile", "appearance", "sessions", "password"],
  sources: ["indexers", "soulseek"],
  downloading: ["download-clients", "after-download", "blocklist-summary"],
  library: ["root-folders", "browse-roots", "library-scan", "subtitles", "cleanup"],
  plex: ["plex-server", "jellyfin-server", "metadata"],
  quality: ["quality-profiles", "metadata-profiles"],
  access: ["users"],
  network: ["local-network", "diagnostics"],
} as const satisfies { readonly [K in SettingsSectionId]: readonly string[] };

/** The group anchors of one settings page. */
export type AnchorOf<P extends SettingsSectionId> = (typeof SECTION_ANCHORS)[P][number];

/** A link to one group of a settings page: `/admin/settings/plex#metadata` for `("plex", "metadata")`. */
export function settingsHref<P extends SettingsSectionId>(page: P, anchor: AnchorOf<P>): string {
  return `${settingsSection(page).path}#${anchor}`;
}

type MovedAnchor = {
  [P in SettingsSectionId]: {
    readonly from: SettingsSectionId;
    readonly to: P;
    readonly anchor: AnchorOf<P>;
  };
}[SettingsSectionId];

const MOVED_ANCHORS: readonly MovedAnchor[] = [
  { from: "sources", to: "plex", anchor: "metadata" },
  { from: "plex", to: "library", anchor: "cleanup" },
];

/** The page a link to a moved group now opens, or `null` when the group did not move. */
export function movedAnchorPath(pathname: string, hash: string): string | null {
  const moved = MOVED_ANCHORS.find(
    ({ from, anchor }) => pathname === settingsSection(from).path && hash === `#${anchor}`,
  );
  return moved === undefined ? null : `${settingsSection(moved.to).path}${hash}`;
}

/**
 * An unsaved-changes registration id: a page and one of that page's anchors, or `wizard`
 * and any anchor (the setup wizard embeds settings cards). Frozen once registered.
 */
export type GuardId =
  | { [P in SettingsSectionId]: `${P}.${AnchorOf<P>}` }[SettingsSectionId]
  | `wizard.${AnchorOf<SettingsSectionId>}`;
