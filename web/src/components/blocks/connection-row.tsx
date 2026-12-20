import { useId, useRef, type ReactNode, type Ref } from "react";
import { Ellipsis, type LucideIcon } from "lucide-react";

import { useFocusOnClose } from "@/components/blocks/connection-editor";
import {
  ResourceActionItems,
  ResourceRowMenu,
  type ResourceRowAction,
} from "@/components/blocks/resource-row";
import { RowTile, SettingsRow } from "@/components/blocks/settings-row";
import { StatusChip } from "@/components/primitives/status-chip";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useLayout } from "@/hooks/useLayout";
import { TONE_TEXT, type ChipStatus, type ReasonTone } from "@/lib/status";
import { cn } from "@/lib/utils";

/** What went wrong with a connection's last test or action, shown under its row. */
export type ConnectionNote =
  | { readonly kind: "error"; readonly error: unknown; readonly fallback: string }
  | { readonly kind: "failed" | "slowed"; readonly text: string };

type RowFix = "test-search" | "test";

function NoteLine({ note }: { note: ConnectionNote }) {
  if (note.kind === "error") {
    return <RowError error={note.error} fallback={note.fallback} />;
  }
  return note.kind === "failed" ? (
    <p role="alert" className="mt-1 text-small text-status-failed">
      {note.text}
    </p>
  ) : (
    <p role="status" className="mt-1 text-small text-muted-foreground">
      {note.text}
    </p>
  );
}

interface ConnectionRowProps {
  readonly icon: LucideIcon;
  readonly name: string;
  readonly chip: ChipStatus;
  /** Why it is broken, in red under the name, or why it sits out with no failure. */
  readonly reason?: string | null | undefined;
  /** `off` sets the reason in the muted colour, for one that is no failure. */
  readonly reasonTone?: ReasonTone | undefined;
  readonly detail: ReactNode;
  /** The phone's line after the chip; `detail` when absent. */
  readonly phoneDetail?: ReactNode;
  readonly fix?: RowFix | null;
  readonly onTest: () => void;
  readonly testPending: boolean;
  /** The menu's actions after Test: Disable or Enable, Delete. */
  readonly actions: readonly ResourceRowAction[];
  readonly menuTriggerRef?: Ref<HTMLButtonElement>;
  /** Whether the row's Edit pane is open. */
  readonly open: boolean;
  /** Opens the row's Edit pane, or closes it while it is open. */
  readonly onEdit: () => void;
  /** The Edit pane's fields and foot, shown under the row while it is open. */
  readonly pane: ReactNode;
  /** What the last test or action found wrong, under the row. */
  readonly note?: ConnectionNote | undefined;
}

/**
 * One indexer or download client in its settings card: its tile, name, chip,
 * the red reason it is broken and its one useful line, then its fix, Edit and a
 * menu of Test, Disable or Enable and Delete. Edit opens the connection's
 * fields in place under the row; on the phone the whole row does, and a benched
 * row is a block with a full-width test search.
 */
export function ConnectionRow({
  icon,
  name,
  chip,
  reason,
  reasonTone = "failed",
  detail,
  phoneDetail = detail,
  fix = null,
  onTest,
  testPending,
  actions,
  menuTriggerRef,
  open,
  onEdit,
  pane,
  note,
}: ConnectionRowProps) {
  const layout = useLayout();
  const paneId = useId();
  const editButton = useRef<HTMLButtonElement>(null);
  useFocusOnClose(open, editButton);
  const outcome = note === undefined ? undefined : <NoteLine note={note} />;
  const menuLabel = `Actions for ${name}`;
  const testItem: ResourceRowAction = {
    id: "test",
    label: testPending ? "Testing…" : "Test",
    onSelect: onTest,
    disabled: testPending,
  };
  const editItem: ResourceRowAction = {
    id: "edit",
    label: open ? "Close" : "Edit",
    onSelect: onEdit,
  };
  const paneBody = open ? (
    <div
      id={paneId}
      role="group"
      aria-label={`Edit ${name}`}
      className="flex flex-col gap-4 px-4 pb-4 lg:pl-16"
    >
      {pane}
    </div>
  ) : null;

  if (layout === "desktop") {
    return (
      <div>
        <SettingsRow
          leading={<RowTile icon={icon} />}
          title={name}
          chip={chip}
          reason={reason}
          reasonTone={reasonTone}
          detail={detail}
          actions={
            <>
              {fix === null || open ? null : (
                <Button
                  variant={fix === "test-search" ? "default" : "outline"}
                  className={DESKTOP_ROW_ACTION}
                  disabled={testPending}
                  aria-label={`${fix === "test-search" ? "Test search" : "Test"} ${name}`}
                  onClick={onTest}
                >
                  {testPending ? "Testing…" : fix === "test-search" ? "Test search" : "Test"}
                </Button>
              )}
              <Button
                ref={editButton}
                type="button"
                variant={open ? "ghost" : "outline"}
                className={DESKTOP_ROW_ACTION}
                aria-expanded={open}
                aria-controls={open ? paneId : undefined}
                aria-label={`${open ? "Close" : "Edit"} ${name}`}
                onClick={onEdit}
              >
                {open ? "Close" : "Edit"}
              </Button>
              {open ? null : (
                <ResourceRowMenu
                  actions={[testItem, ...actions]}
                  menuLabel={menuLabel}
                  menuTriggerRef={menuTriggerRef}
                />
              )}
            </>
          }
          error={outcome}
        />
        {paneBody}
      </div>
    );
  }

  if (fix === "test-search") {
    return (
      <div data-slot="settings-row">
        <div className="px-4 pt-3 pb-4">
          <div className="flex min-h-7 items-center gap-3">
            <span className="min-w-0 flex-1 truncate text-body-m font-medium">{name}</span>
            <StatusChip status={chip} />
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  ref={menuTriggerRef}
                  variant="ghost"
                  size="icon"
                  aria-label={menuLabel}
                  className="-my-2 -mr-2 size-11"
                >
                  <Ellipsis aria-hidden />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent>
                <ResourceActionItems actions={[editItem, ...actions]} />
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
          {reason ? <p className={cn("mt-1 text-small", TONE_TEXT[reasonTone])}>{reason}</p> : null}
          <p className="text-small text-muted-foreground">{detail}</p>
          <Button
            className="mt-3 h-11 w-full text-body-m"
            disabled={testPending}
            aria-label={`Test search ${name}`}
            onClick={onTest}
          >
            {testPending ? "Testing…" : "Test search"}
          </Button>
          {outcome}
        </div>
        {paneBody}
      </div>
    );
  }

  return (
    <div>
      <SettingsRow
        leading={<RowTile icon={icon} />}
        title={name}
        reason={reason}
        reasonTone={reasonTone}
        detail={
          <>
            <StatusChip status={chip} variant="inline" />
            {" · "}
            {phoneDetail}
          </>
        }
        expanded={open}
        onOpen={onEdit}
        {...(open
          ? {
              actions: (
                <ResourceRowMenu
                  actions={actions}
                  menuLabel={menuLabel}
                  menuTriggerRef={menuTriggerRef}
                  className="size-11"
                />
              ),
            }
          : {})}
        error={outcome}
      />
      {paneBody}
    </div>
  );
}
