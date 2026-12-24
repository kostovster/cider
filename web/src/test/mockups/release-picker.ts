import type { IndexerView, ReleaseSearchView, ReleaseView } from "@/lib/api";
import { makeReleaseSearch, makeReleaseView, NO_INDEXER_USE } from "@/test/fixtures";
import { DAY_SECS, GB } from "@/test/mockups/measures";

// R2-05's indexer: the one that answered the season search.
export const PIRATE_BAY: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["5000"],
  created_at: 1_700_000_000,
  enabled: true,
  has_secret: false,
  id: 1,
  kind: "the_pirate_bay",
  name: "The Pirate Bay",
  priority: 1,
  url: "https://tpb.example",
};

// The R2-05 season 1 search: six packs ranked by the server, and two indexers that failed.
export function makeReleasePickerMockup(nowMs: number): ReleaseSearchView {
  const now = Math.floor(nowMs / 1000);
  const pack = (
    id: string,
    title: string,
    quality: string,
    gb: number,
    seeders: number,
    days: number,
    blocklisted = false,
  ): ReleaseView =>
    makeReleaseView({
      release_id: id,
      title,
      quality,
      size_bytes: Math.round(gb * GB),
      seeders,
      published_at: now - days * DAY_SECS,
      blocklisted,
      served_by: PIRATE_BAY.name,
      indexers: [PIRATE_BAY.name],
      download_url: `magnet:?xt=urn:btih:${id}`,
    });
  return makeReleaseSearch(
    [
      pack("flux", "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX", "WebDl1080p", 18.4, 214, 215),
      pack(
        "ntb",
        "MobLand.S01.COMPLETE.1080p.PMTP.WEB-DL.DDP5.1.H.264-NTb",
        "WebDl1080p",
        17.9,
        96,
        214,
      ),
      pack(
        "ethel",
        "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-ETHEL",
        "WebDl1080p",
        18.0,
        31,
        185,
        true,
      ),
      pack(
        "playweb",
        "MobLand.S01.REPACK.1080p.AMZN.WEB-DL.DDP5.1.H.264-playWEB",
        "WebDl1080p",
        18.1,
        9,
        3,
      ),
      pack(
        "kontrast",
        "MobLand.S01.1080p.WEBRip.x265.10bit.AAC5.1-KONTRAST",
        "WebDl1080p",
        6.1,
        141,
        155,
      ),
      pack("flux720", "MobLand.S01.720p.AMZN.WEB-DL.DDP5.1.H.264-FLUX", "WebDl720p", 9.2, 58, 216),
    ],
    [
      { indexer: "RuTracker", reason: "login failed (403)" },
      { indexer: "Internet Archive", reason: "timed out after 20 s" },
    ],
  );
}
