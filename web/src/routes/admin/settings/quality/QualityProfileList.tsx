import { useState, type RefObject } from "react";

import { api } from "@/lib/api";
import type { QualityProfileView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { LIBRARY_MEDIA, MEDIA } from "@/lib/libraryMedia";
import {
  ANY_LANGUAGE,
  QUALITY_TIERS,
  profileLanguageLabel,
  qualityTierLabel,
} from "@/lib/movieMeta";
import { LAST_RESORT_AUDIO_TIER, audioQualityLabel } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { CANT_EDIT } from "@/lib/status";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { useReturnFocus } from "@/components/primitives/guarded-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { useLayout } from "@/hooks/useLayout";
import { ProfileMenu } from "@/routes/admin/settings/quality/ProfileMenu";
import { QualityProfileDialog } from "@/routes/admin/settings/quality/QualityProfileDialog";
import { useDeleteProfile } from "@/routes/admin/settings/quality/useDeleteProfile";
import { qualityProfileValues } from "@/routes/admin/settings/quality-profile-schema";

function byMediaType(profiles: readonly QualityProfileView[]): QualityProfileView[] {
  const rank = (profile: QualityProfileView) => LIBRARY_MEDIA.indexOf(profile.media_type);
  return [...profiles].sort((a, b) => rank(a) - rank(b));
}

const RESOLUTION = /(480p|720p|1080p|2160p)$/;

// Unknown and SDTV have no resolution, so they read as their own labels.
function resolutionOf(tier: string): string {
  return RESOLUTION.exec(tier)?.[1] ?? qualityTierLabel(tier);
}

function resolutionRange(profile: QualityProfileView): string {
  const resolutions = [
    ...new Set(QUALITY_TIERS.filter((tier) => profile.allowed.includes(tier)).map(resolutionOf)),
  ];
  const first = resolutions[0] ?? "";
  return resolutions.length === 1 ? `${first} only` : `${first}–${resolutions.at(-1) ?? ""}`;
}

// MP3-V0 is named apart, as a last resort, unless it is all the profile ranks.
function audioLines(profile: QualityProfileView): { desktop: string; phone: string } {
  const lastResort = audioQualityLabel(LAST_RESORT_AUDIO_TIER);
  const preferred = profile.preferred_order
    .filter((tier) => tier !== LAST_RESORT_AUDIO_TIER)
    .map(audioQualityLabel)
    .join(", then ");
  if (preferred === "") {
    return { desktop: `${lastResort} only`, phone: `${lastResort} only` };
  }
  return {
    desktop: profile.preferred_order.includes(LAST_RESORT_AUDIO_TIER)
      ? `${preferred} · ${lastResort} as a last resort`
      : preferred,
    phone: preferred,
  };
}

function summaryLine(profile: QualityProfileView): string {
  if (profile.media_type === "music") {
    return audioLines(profile).desktop;
  }
  const upgrades = profile.upgrade_allowed
    ? `upgrades until ${qualityTierLabel(profile.cutoff)}`
    : "no upgrades";
  const language =
    profile.language === ANY_LANGUAGE ? "any language" : profileLanguageLabel(profile.language);
  return `${resolutionRange(profile)} · ${upgrades} · ${language}`;
}

function phoneLine(profile: QualityProfileView): string {
  const range =
    profile.media_type === "music" ? audioLines(profile).phone : resolutionRange(profile);
  return `${MEDIA[profile.media_type].label} · ${range}`;
}

function usage(profile: QualityProfileView): string {
  if (profile.title_count === 0) {
    return "Unused";
  }
  return formatCountOf(profile.title_count, MEDIA[profile.media_type]);
}

function ProfileRow({
  profile,
  profiles,
  focusAfterDelete,
}: {
  profile: QualityProfileView;
  profiles: readonly QualityProfileView[];
  focusAfterDelete: RefObject<HTMLElement | null>;
}) {
  const layout = useLayout();
  const [editing, setEditing] = useState(false);
  const editFocus = useReturnFocus<HTMLButtonElement>();
  const deletion = useDeleteProfile({
    profile,
    description: "The profile is removed. Titles already using it must be reassigned.",
    remove: () => api.deleteQualityProfile(profile.id),
    deletedToast: "Quality profile deleted",
    listKey: queryKeys.qualityProfiles(),
    focusAfterDelete,
  });
  const values = qualityProfileValues(profile);
  const media = MEDIA[profile.media_type];
  const library = media.label;
  const tile = <RowTile icon={media.icon} />;
  const line =
    values === null
      ? `This profile names quality tiers outside the ${library} ladder.`
      : layout === "phone"
        ? phoneLine(profile)
        : summaryLine(profile);
  const menu = profile.seeded ? null : (
    <ProfileMenu
      label={`More for ${profile.name}, ${library}`}
      menuRef={deletion.menuRef}
      // Fire-and-forget is safe: remove catches every failure and shows it.
      onDelete={() => void deletion.remove()}
    />
  );
  // An editor that cannot open holds no Delete, so that phone row keeps the menu.
  const phoneRow =
    values === null
      ? { chip: CANT_EDIT, ...(menu === null ? {} : { actions: menu }) }
      : { onOpen: () => setEditing(true) };

  return (
    <>
      {layout === "phone" ? (
        <SettingsRow leading={tile} title={profile.name} {...phoneRow} detail={line} wrapDetail />
      ) : (
        <SettingsRow
          leading={tile}
          title={profile.name}
          tag={library}
          {...(values === null ? { chip: CANT_EDIT } : {})}
          detail={line}
          actions={
            <>
              <span className="text-small whitespace-nowrap text-muted-foreground">
                {usage(profile)}
              </span>
              <Button
                ref={editFocus.ref}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                disabled={values === null}
                onClick={() => setEditing(true)}
                aria-label={`Edit ${profile.name}, ${library}`}
              >
                Edit
              </Button>
              {menu ?? <span aria-hidden className="size-9" />}
            </>
          }
        />
      )}
      {editing && values !== null ? (
        <QualityProfileDialog
          editing={{ id: profile.id, values }}
          profiles={profiles}
          onClose={() => setEditing(false)}
          {...(layout === "desktop"
            ? { onCloseAutoFocus: editFocus.onCloseAutoFocus }
            : profile.seeded
              ? {}
              : // Fire-and-forget is safe: remove catches every failure and shows it.
                { onDelete: () => void deletion.remove() })}
        />
      ) : null}
      {deletion.dialog}
    </>
  );
}

/**
 * The quality profiles, one row each: its library, one line saying what it grabs
 * and how far it upgrades, and from `lg` how many titles use it and Edit; below
 * `lg` the row opens its editor. A profile cider did not seed can also be deleted.
 */
export function QualityProfileList({
  profiles,
  focusAfterDelete,
}: {
  profiles: readonly QualityProfileView[];
  /** Takes focus once a deleted profile's row is gone. */
  focusAfterDelete: RefObject<HTMLElement | null>;
}) {
  return (
    <div className={SETTINGS_CARD}>
      {byMediaType(profiles).map((profile) => (
        <ProfileRow
          key={profile.id}
          profile={profile}
          profiles={profiles}
          focusAfterDelete={focusAfterDelete}
        />
      ))}
    </div>
  );
}
