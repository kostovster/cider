import type { Ref } from "react";
import { Ellipsis, type LucideIcon } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

export interface ResourceRowAction {
  id: string;
  label: string;
  icon?: LucideIcon;
  onSelect: () => void;
  /** Styling and ordering only: the block does not confirm, so `onSelect` must. */
  destructive?: boolean;
  disabled?: boolean;
}

function ActionItem({ action }: { action: ResourceRowAction }) {
  const Icon = action.icon;
  return (
    <DropdownMenuItem
      variant={action.destructive ? "destructive" : "default"}
      disabled={action.disabled ?? false}
      onSelect={() => action.onSelect()}
    >
      {Icon ? <Icon aria-hidden /> : null}
      {action.label}
    </DropdownMenuItem>
  );
}

/** A row menu's items: the safe actions, then the destructive ones after a separator. */
export function ResourceActionItems({ actions }: { actions: readonly ResourceRowAction[] }) {
  const safeActions = actions.filter((action) => !action.destructive);
  const destructiveActions = actions.filter((action) => action.destructive);
  return (
    <>
      {safeActions.map((action) => (
        <ActionItem key={action.id} action={action} />
      ))}
      {safeActions.length > 0 && destructiveActions.length > 0 ? <DropdownMenuSeparator /> : null}
      {destructiveActions.map((action) => (
        <ActionItem key={action.id} action={action} />
      ))}
    </>
  );
}

/** A row's actions behind one overflow button, destructive ones last after a separator. */
export function ResourceRowMenu({
  actions,
  menuLabel,
  menuTriggerRef,
  className,
}: {
  actions: readonly ResourceRowAction[];
  menuLabel: string;
  menuTriggerRef?: Ref<HTMLButtonElement> | undefined;
  className?: string;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          ref={menuTriggerRef}
          variant="ghost"
          size="icon"
          aria-label={menuLabel}
          className={className}
        >
          <Ellipsis aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent>
        <ResourceActionItems actions={actions} />
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
