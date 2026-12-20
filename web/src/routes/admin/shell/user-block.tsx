import { LogOut, User } from "lucide-react";
import { useNavigate } from "react-router";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useMe } from "@/hooks/useMe";
import { initialOf } from "@/lib/format";
import { cn } from "@/lib/utils";
import { settingsSection } from "@/routes/admin/settings/sections";
import { useLogout } from "@/routes/admin/shell/logout";

// The shell resolved `GET /api/me` before mounting, so this reads the cache.
function useSignedInUser() {
  return useMe().data?.user;
}

/** An account's initial in a circle, the signed-in operator's unless `username` names another; 32 px unless `className` sizes it. */
export function UserAvatar({ username, className }: { username?: string; className?: string }) {
  const user = useSignedInUser();
  const name = username ?? user?.username;
  return (
    <span
      aria-hidden
      className={cn(
        "grid size-8 shrink-0 place-items-center rounded-full bg-secondary text-small font-semibold text-foreground",
        className,
      )}
    >
      {name === undefined ? "" : initialOf(name)}
    </span>
  );
}

/** The sidebar's foot: avatar, name and role, opening a menu with Account and Log out. */
export function UserBlock() {
  const navigate = useNavigate();
  const user = useSignedInUser();
  const { logOut, pending } = useLogout();

  return (
    <div className="mt-2 h-13 shrink-0 border-t border-sidebar-border pt-2">
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            aria-label="Account menu"
            className="flex h-full w-full items-center gap-2.5 rounded-md px-2 text-left transition-colors hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none data-[state=open]:bg-sidebar-accent hover:[&_.text-sidebar-foreground]:text-sidebar-accent-foreground data-[state=open]:[&_.text-sidebar-foreground]:text-sidebar-accent-foreground"
          >
            <UserAvatar />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-small font-medium text-sidebar-accent-foreground">
                {user?.username}
              </span>
              <span className="block truncate text-caption text-sidebar-foreground capitalize">
                {user?.role}
              </span>
            </span>
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          side="top"
          align="start"
          className="w-(--radix-dropdown-menu-trigger-width)"
        >
          <DropdownMenuItem onSelect={() => navigate(settingsSection("account").path)}>
            <User aria-hidden />
            Account
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem variant="destructive" disabled={pending} onSelect={logOut}>
            <LogOut aria-hidden />
            Log out
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}
