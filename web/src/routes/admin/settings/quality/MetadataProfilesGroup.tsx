import { useRef, useState, type RefObject } from "react";
import { useQuery } from "@tanstack/react-query";
import { Disc3, Plus } from "lucide-react";

import { api } from "@/lib/api";
import type { MetadataProfileView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { CANT_EDIT } from "@/lib/status";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { useReturnFocus } from "@/components/primitives/guarded-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout } from "@/hooks/useLayout";
import { MetadataProfileDialog } from "@/routes/admin/settings/quality/MetadataProfileDialog";
import { ProfileMenu } from "@/routes/admin/settings/quality/ProfileMenu";
import { useDeleteProfile } from "@/routes/admin/settings/quality/useDeleteProfile";
import {
  metadataProfileValues,
  releaseTypesSummary,
} from "@/routes/admin/settings/quality/metadata-profile-schema";

const DEFAULT_TAG = (
  <span className="inline-flex h-6 items-center rounded-md bg-secondary px-2 text-caption font-medium text-muted-on-fill">
    Default
  </span>
);

function ProfileRow({
  profile,
  focusAfterDelete,
}: {
  profile: MetadataProfileView;
  focusAfterDelete: RefObject<HTMLElement | null>;
}) {
  const layout = useLayout();
  const [editing, setEditing] = useState(false);
  const editFocus = useReturnFocus<HTMLButtonElement>();
  const values = metadataProfileValues(profile);
  const deletion = useDeleteProfile({
    profile,
    description: "The profile is removed. A profile an artist still uses cannot be deleted.",
    remove: () => api.deleteMetadataProfile(profile.id),
    deletedToast: "Metadata profile deleted",
    listKey: queryKeys.metadataProfiles(),
    focusAfterDelete,
  });
  const summary =
    values === null
      ? "This profile uses a kind or release type this version of cider doesn't know."
      : releaseTypesSummary(values.allowed_release_types);
  const tile = <RowTile icon={Disc3} />;
  const menu = profile.seeded ? null : (
    <ProfileMenu
      label={`More for ${profile.name}`}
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
        <SettingsRow
          leading={tile}
          title={profile.name}
          {...phoneRow}
          detail={profile.is_default ? `Default · ${summary}` : summary}
          wrapDetail
        />
      ) : (
        <SettingsRow
          leading={tile}
          title={profile.name}
          {...(profile.is_default ? { tag: DEFAULT_TAG } : {})}
          {...(values === null ? { chip: CANT_EDIT } : {})}
          detail={summary}
          actions={
            <>
              <Button
                ref={editFocus.ref}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                disabled={values === null}
                onClick={() => setEditing(true)}
                aria-label={`Edit ${profile.name}`}
              >
                Edit
              </Button>
              {menu ?? <span aria-hidden className="size-9" />}
            </>
          }
        />
      )}
      {editing && values !== null ? (
        <MetadataProfileDialog
          editing={{ id: profile.id, seeded: profile.seeded, values }}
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
 * Settings › Quality › Album types (the metadata profiles): one row per profile
 * with the release types it follows. From `lg` each row's Edit opens it and Add
 * sits in the heading; below it a row opens its editor. A profile cider did not
 * seed can also be deleted.
 */
export function MetadataProfilesGroup() {
  const layout = useLayout();
  const [creating, setCreating] = useState(false);
  const afterDelete = useRef<HTMLDivElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const list = useQuery(queries.metadataProfiles());

  return (
    <SettingsGroup
      anchor="metadata-profiles"
      title="Album types"
      drawn
      {...(list.data ? { count: list.data.length } : {})}
      {...(layout === "desktop"
        ? {
            description: "Which releases cider follows for an artist.",
            actions: (
              <Button
                ref={addButton}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                aria-label="Add album type"
                onClick={() => setCreating(true)}
              >
                <Plus aria-hidden />
                Add
              </Button>
            ),
          }
        : {})}
    >
      <div ref={afterDelete} tabIndex={-1} className="outline-none">
        <QueryBand
          query={list}
          loading={<Skeleton aria-hidden className="h-42 w-full rounded-lg" />}
          title="Couldn't load album types"
          fallbackMessage="Failed to load album types."
        >
          {(profiles) =>
            profiles.length === 0 ? (
              <p className="text-small text-muted-foreground">No album types.</p>
            ) : (
              <div className={SETTINGS_CARD}>
                {profiles.map((profile) => (
                  <ProfileRow
                    key={profile.id}
                    profile={profile}
                    focusAfterDelete={layout === "desktop" ? addButton : afterDelete}
                  />
                ))}
              </div>
            )
          }
        </QueryBand>
      </div>
      {creating ? (
        <MetadataProfileDialog editing={null} onClose={() => setCreating(false)} />
      ) : null}
    </SettingsGroup>
  );
}
