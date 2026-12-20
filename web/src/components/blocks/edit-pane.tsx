import { useId, type ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { usePaneToggle, type EditPane } from "@/components/blocks/edit-pane-state";
import { RowTile, SettingsRow } from "@/components/blocks/settings-row";
import { Button } from "@/components/ui/button";
import { useLayout } from "@/hooks/useLayout";
import type { ChipStatus } from "@/lib/status";
import type { SettingsAnchor } from "@/routes/admin/settings/settings-registry";

/** A row that is a settings anchor of its own: a `<section id>` named by its title, always mounted. */
export function RowSection({
  anchor,
  title,
  children,
}: {
  anchor: SettingsAnchor;
  title: string;
  children: ReactNode;
}) {
  return (
    <section
      id={anchor}
      tabIndex={-1}
      aria-label={title}
      className="scroll-mt-6 outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset data-[highlighted]:ring-2 data-[highlighted]:ring-ring/60 data-[highlighted]:ring-inset"
    >
      {children}
    </section>
  );
}

interface EditPaneRowProps {
  icon: LucideIcon;
  title: string;
  chip?: ChipStatus;
  /** The one facts line from `lg`. */
  facts?: ReactNode;
  /** The phone's line after the chip. */
  phoneFacts?: ReactNode;
  /** Why the connection fails, under the line. */
  reason?: ReactNode;
  /** Connect for a connection not set up; Edit otherwise. */
  editLabel?: "Edit" | "Connect";
  pane: EditPane;
  /** Whether the pane's form holds unsaved edits, which Close asks before dropping. */
  isDirty: boolean;
  /** Drops the pane's unsaved edits as its Close does. */
  onDiscard: () => void;
  /** The pane's fields, its Test and verdict, and its form's save bar. */
  children: ReactNode;
}

/** A pane's Edit (or Connect) button from `lg`, reading Close while the pane is open. */
export function EditPaneButton({
  pane,
  toggle,
  title,
  label = "Edit",
  controls,
}: {
  pane: EditPane;
  toggle: () => void;
  /** What the button names to a screen reader after its word: "Edit Plex". */
  title: string;
  label?: "Edit" | "Connect" | "Change";
  /** The pane's id while it is open. */
  controls?: string;
}) {
  return (
    <Button
      type="button"
      variant={pane.open ? "ghost" : "outline"}
      className={DESKTOP_ROW_ACTION}
      aria-expanded={pane.open}
      aria-controls={pane.open ? controls : undefined}
      aria-label={`${pane.open ? "Close" : label} ${title}`}
      onClick={toggle}
    >
      {pane.open ? "Close" : label}
    </Button>
  );
}

/**
 * A settings row whose fields open in place under it: from `lg` Edit (or Connect)
 * turns into Close, below it the whole row opens and closes the pane. Close
 * drops the form's edits, asking first while it is dirty.
 */
export function EditPaneRow({
  icon,
  title,
  chip,
  facts,
  phoneFacts,
  reason,
  editLabel = "Edit",
  pane,
  isDirty,
  onDiscard,
  children,
}: EditPaneRowProps) {
  const layout = useLayout();
  const paneId = useId();
  const { toggle, discardDialog } = usePaneToggle(pane, { isDirty, onDiscard });
  const row =
    layout === "phone" ? (
      <SettingsRow
        leading={<RowTile icon={icon} />}
        title={title}
        reason={reason}
        detail={
          <>
            {chip ? <StatusChip status={chip} variant="inline" /> : null}
            {chip && phoneFacts ? " · " : null}
            {phoneFacts}
          </>
        }
        expanded={pane.open}
        onOpen={toggle}
      />
    ) : (
      <SettingsRow
        leading={<RowTile icon={icon} />}
        title={title}
        {...(chip ? { chip } : {})}
        reason={reason}
        detail={facts}
        actions={
          <EditPaneButton
            pane={pane}
            toggle={toggle}
            title={title}
            label={editLabel}
            controls={paneId}
          />
        }
      />
    );
  return (
    <div>
      {row}
      {pane.open ? (
        <div id={paneId} className="flex flex-col gap-4 px-4 pb-4 lg:pl-16">
          {children}
        </div>
      ) : null}
      {discardDialog}
    </div>
  );
}
