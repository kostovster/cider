import { Link } from "react-router";

import type { SectionHealth } from "@/lib/attention";
import { cn } from "@/lib/utils";
import {
  SETTINGS_SECTIONS,
  type SettingsSection,
  type SettingsSectionId,
} from "@/routes/admin/settings/sections";

const HEALTH_DOT: Readonly<Record<SectionHealth, { dot: string; words: string }>> = {
  failed: { dot: "bg-status-failed-dot", words: "(failing)" },
  missing: { dot: "bg-status-missing-dot", words: "(needs attention)" },
};

interface SettingsNavProps {
  // null on the index.
  current: { readonly id: SettingsSectionId; readonly ownPage: boolean } | null;
  health: Readonly<Partial<Record<SettingsSectionId, SectionHealth>>>;
  isDirty: (id: SettingsSectionId) => boolean;
}

function NavItem({
  section,
  selected,
  ownPage,
  health,
  dirty,
}: {
  section: SettingsSection;
  selected: boolean;
  ownPage: boolean;
  health: SectionHealth | undefined;
  dirty: boolean;
}) {
  const Icon = section.icon;
  return (
    <Link
      to={section.path}
      aria-current={selected ? (ownPage ? "page" : "true") : undefined}
      className={cn(
        "flex h-9 items-center gap-2.5 rounded-md px-2.5 text-body font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
        selected
          ? "bg-secondary text-foreground"
          : "text-muted-foreground hover:bg-secondary hover:text-foreground",
      )}
    >
      <Icon aria-hidden className={cn("size-4 shrink-0", selected && "text-link")} />
      <span className="min-w-0 truncate">{section.label}</span>
      {dirty ? (
        <>
          <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-link" />{" "}
          <span className="sr-only">(unsaved changes)</span>
        </>
      ) : null}
      {health === undefined ? null : (
        <>
          <span
            aria-hidden
            className={cn("ml-auto size-2 shrink-0 rounded-full", HEALTH_DOT[health].dot)}
          />{" "}
          <span className="sr-only">{HEALTH_DOT[health].words}</span>
        </>
      )}
    </Link>
  );
}

/**
 * The 200 px settings navigation: Account set apart above the seven sections, a
 * failed- or missing-tone dot on a section that needs the operator, a blue one while a form
 * in it has unsaved changes.
 */
export function SettingsNav({ current, health, isDirty }: SettingsNavProps) {
  return (
    <nav aria-label="Settings sections" className="sticky top-8 flex flex-col gap-0.5">
      {SETTINGS_SECTIONS.map((section) => (
        <div key={section.id} className={cn(section.id === "account" && "mb-3.5")}>
          <NavItem
            section={section}
            selected={current?.id === section.id}
            ownPage={current?.ownPage ?? false}
            health={health[section.id]}
            dirty={isDirty(section.id)}
          />
        </div>
      ))}
    </nav>
  );
}
