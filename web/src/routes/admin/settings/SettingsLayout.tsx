import { createContext, useContext, useState, type ComponentType, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Navigate, Outlet, useLocation, useMatch } from "react-router";

import { SettingsNav } from "@/components/blocks/settings-nav";
import { ContentContainer } from "@/components/primitives/content-container";
import { Heading } from "@/components/primitives/heading";
import { PageHeader } from "@/components/primitives/page-header";
import { PageTitle } from "@/components/primitives/page-title";
import { useUnsavedChanges } from "@/components/primitives/unsaved-changes";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { useHome } from "@/hooks/useHome";
import { useLayout } from "@/hooks/useLayout";
import { sectionHealth } from "@/lib/attention";
import { ADMIN_HOME } from "@/lib/pages";
import {
  movedAnchorPath,
  SETTINGS_ROOT,
  settingsPlaceFor,
  type SettingsPlace,
  type SettingsSectionId,
} from "@/lib/settingsSections";
import { cn } from "@/lib/utils";
import { QualityPhoneAdd } from "@/routes/admin/settings/sections/Quality";
import { PhoneHeaderAction } from "@/routes/admin/settings/phone-header-action";
import { PhoneHeaderSlot } from "@/routes/admin/settings/phone-header-slot";

const HOME = { label: "Home", to: ADMIN_HOME } as const;
const SETTINGS = { label: "Settings", to: SETTINGS_ROOT } as const;

const SectionActionsSlot = createContext<HTMLElement | null>(null);

/** A section page's action, shown beside the section's name from `lg` and in its pushed header below it. */
export function SectionActions({ children }: { children: ReactNode }) {
  const heading = useContext(SectionActionsSlot);
  return heading === null ? (
    <PhoneHeaderAction>{children}</PhoneHeaderAction>
  ) : (
    createPortal(children, heading)
  );
}

const PHONE_ACTIONS: Partial<Record<SettingsSectionId, ComponentType>> = {
  quality: QualityPhoneAdd,
};

function PhoneHeader({
  place,
  slot,
}: {
  place: SettingsPlace;
  slot: (element: HTMLElement | null) => void;
}) {
  if (place.kind === "index") {
    return <PageHeader title="Settings" back={HOME} />;
  }
  if (!place.ownPage) {
    return null;
  }
  const Actions = PHONE_ACTIONS[place.section.id];
  return (
    <PageHeader
      title={place.section.label}
      back={SETTINGS}
      phoneActions={
        <>
          {Actions === undefined ? null : <Actions />}
          <span ref={slot} className="contents" />
        </>
      }
    />
  );
}

/**
 * The settings shell. From `lg`: the Settings title, the section navigation and
 * the page, which a section opens with its name. Below it, each page is pushed:
 * the index from Home, a section from the index. A `#anchor` in the URL brings
 * that group into view.
 */
export function SettingsLayout() {
  const settingsMatch = useMatch(`${SETTINGS_ROOT}/*`);
  const layout = useLayout();
  const home = useHome();
  const { dirty } = useUnsavedChanges();
  const [slot, setSlot] = useState<HTMLElement | null>(null);
  const [headingSlot, setHeadingSlot] = useState<HTMLElement | null>(null);
  const { hash } = useLocation();
  useAnchorHighlight();

  if (!settingsMatch) {
    throw new Error("SettingsLayout rendered outside /admin/settings");
  }
  // The match holds the percent-decoded path the router routed on; routing also ignores case and a trailing slash.
  const pathname = settingsMatch.pathname.toLowerCase().replace(/\/+$/, "");
  const moved = movedAnchorPath(pathname, hash);
  if (moved !== null) {
    return <Navigate to={moved} replace />;
  }
  const place = settingsPlaceFor(pathname);
  const phone = layout === "phone";
  const isDirty = (id: SettingsSectionId) => dirty.some((source) => source.id.startsWith(`${id}.`));
  const current =
    place.kind === "section" ? { id: place.section.id, ownPage: place.ownPage } : null;

  // One tree at both widths: the Outlet keeps its place and its parents' types, so a
  // width crossing `lg` swaps only the chrome and never remounts the open section.
  return (
    <ContentContainer className={cn("flex flex-col", phone ? "gap-4" : "gap-6")}>
      {phone ? (
        <PhoneHeader place={place} slot={setSlot} />
      ) : (
        <PageTitle {...(place.kind === "section" ? { tab: place.section.label } : {})}>
          Settings
        </PageTitle>
      )}
      <div
        className={phone ? "contents" : "grid grid-cols-[200px_minmax(0,1fr)] items-start gap-8"}
      >
        {phone ? null : (
          <SettingsNav
            current={current}
            health={home.data ? sectionHealth(home.data) : {}}
            isDirty={isDirty}
          />
        )}
        <div className={phone ? "contents" : "flex min-w-0 flex-col gap-6"}>
          {!phone && place.kind === "section" && place.ownPage ? (
            <div className="flex min-h-9 items-center justify-between gap-4">
              <Heading level={2}>{place.section.label}</Heading>
              <div ref={setHeadingSlot} className="flex shrink-0 items-center gap-2 empty:hidden" />
            </div>
          ) : null}
          <PhoneHeaderSlot.Provider value={phone ? slot : null}>
            <SectionActionsSlot.Provider value={phone ? null : headingSlot}>
              <Outlet />
            </SectionActionsSlot.Provider>
          </PhoneHeaderSlot.Provider>
        </div>
      </div>
    </ContentContainer>
  );
}
