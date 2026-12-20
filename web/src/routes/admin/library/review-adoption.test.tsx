import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import type { AlbumAdoption } from "@/lib/api";
import { AdoptionDetail } from "@/routes/admin/library/review-adoption";

function adoption(overrides: Partial<AlbumAdoption>): AlbumAdoption {
  return {
    album_id: 7,
    artist: "Daft Punk",
    title: "Discovery",
    monitored: true,
    recorded: 1,
    already_recorded: 0,
    removed: 0,
    unrecorded: [],
    ...overrides,
  };
}

describe("AdoptionDetail", () => {
  it("counts files with thousands separators", () => {
    render(
      <AdoptionDetail
        adoption={adoption({
          recorded: 1234,
          already_recorded: 2500,
          unrecorded: Array.from({ length: 1001 }, (_, i) => ({
            file: `CD${i}/01.flac`,
            reason: "no track of the album matches it",
            cause: "no_track" as const,
          })),
        })}
      />,
    );

    expect(
      screen.getByText("Recorded 1,234 files; 2,500 files were already recorded."),
    ).toBeVisible();
    expect(screen.getByText("Left out 1,001 files:")).toBeVisible();
  });

  it("says how many duplicate files the Adopt deleted, and nothing when none", () => {
    const { unmount } = render(<AdoptionDetail adoption={adoption({ removed: 2 })} />);
    expect(screen.getByText("Deleted 2 duplicate files.")).toBeVisible();
    unmount();

    render(<AdoptionDetail adoption={adoption({ removed: 0 })} />);
    expect(screen.queryByText(/duplicate/)).toBeNull();
  });
});
