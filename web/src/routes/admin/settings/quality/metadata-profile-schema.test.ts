import { describe, expect, it } from "vitest";

import type { MetadataProfileView } from "@/lib/api";

import { metadataProfileValues, releaseTypesForKind } from "./metadata-profile-schema";

const ALBUMS_ONLY: MetadataProfileView = {
  allowed_release_types: ["Album"],
  created_at: "2026-11-29T00:00:00Z",
  id: 4,
  is_default: true,
  kind: "AlbumsOnly",
  name: "Albums only",
  seeded: true,
};

describe("metadata profile kinds", () => {
  it("starts the albums-only kind from albums alone", () => {
    expect(releaseTypesForKind("AlbumsOnly")).toEqual(["Album"]);
  });

  it("reads the default albums-only profile into an edit form", () => {
    expect(metadataProfileValues(ALBUMS_ONLY)).toEqual({
      name: "Albums only",
      kind: "AlbumsOnly",
      allowed_release_types: ["Album"],
    });
  });
});
