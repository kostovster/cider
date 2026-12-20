import { useRef } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { KeyRound, ShieldX } from "lucide-react";
import { toast } from "sonner";

import { api, ApiError, errorMessage, type ApiKeyView, type UserView } from "@/lib/api";
import { formatAge } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { useLayout } from "@/hooks/useLayout";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { ErrorState } from "@/components/primitives/error-state";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";

function lastUsed(key: ApiKeyView): string {
  return key.last_used_at == null ? "never used" : `last used ${formatAge(key.last_used_at)} ago`;
}

const REVOKE_PHONE =
  "h-11 px-2 text-body-m font-medium text-link hover:bg-transparent hover:text-link";

interface UserKeysListProps {
  /** The list's DOM id, for its toggle's `aria-controls`. */
  id: string;
  user: UserView;
  /**
   * Where focus goes once a revoke has removed its key's row; `keysRemain` says
   * whether the account still owns other keys.
   */
  revokedFocus: (keysRemain: boolean) => HTMLElement | null;
}

/** The API keys one account owns, each with its prefix, when it was last used and a confirmed Revoke. */
export function UserKeysList({ id, user, revokedFocus }: UserKeysListProps) {
  const desktop = useLayout() === "desktop";
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const revokeButtons = useRef(new Map<number, HTMLButtonElement>());
  const keys = useQuery({
    queryKey: queryKeys.userKeys(user.id),
    queryFn: ({ signal }) => api.listUserKeys(user.id, signal),
  });

  const handleRevoke = async (key: ApiKeyView, keysRemain: boolean) => {
    let attempted = false;
    let gone = false;
    try {
      await confirm({
        icon: ShieldX,
        title: `Revoke ${key.name}?`,
        description: "Requests made with this key are refused from now on. This can't be undone.",
        confirmLabel: "Revoke key",
        action: async () => {
          attempted = true;
          try {
            await api.revokeUserKey(user.id, key.id);
          } catch (err) {
            gone = err instanceof ApiError && err.status === 404;
            throw err;
          }
        },
        // A 404 means the key is already gone, so its row leaves with the refetch
        // below and focus needs the same surviving target as a revoke.
        returnFocus: (revoked) =>
          revoked || gone ? revokedFocus(keysRemain) : revokeButtons.current.get(key.id),
      });
    } catch (err) {
      // Only a revoke whose dialog another confirm replaced fails out here, so
      // its failure has nowhere else to show.
      if (!(err instanceof ConfirmCancelledError)) {
        toast.error(`Couldn't revoke ${key.name}`, {
          description: err instanceof ApiError ? err.message : undefined,
        });
      }
    }
    // A revoke that failed and was closed may still have changed the list (a
    // 404 for a key revoked elsewhere), and the user row shows the key count.
    if (attempted) {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: queryKeys.userKeys(user.id) }),
        queryClient.invalidateQueries({ queryKey: queryKeys.users() }),
      ]);
    }
  };

  return (
    <div id={id}>
      {keys.isPending ? (
        <Skeleton className="h-16 w-full rounded-lg" />
      ) : keys.isError ? (
        <ErrorState
          title="Couldn't load API keys"
          message={errorMessage(keys.error, "Failed to load API keys.")}
          // Fire-and-forget is safe: the query renders its own outcome.
          onRetry={() => void keys.refetch()}
        />
      ) : keys.data.length === 0 ? (
        <p className="text-small text-muted-foreground">No API keys.</p>
      ) : (
        <ul role="list" aria-label={`API keys for ${user.username}`} className={SETTINGS_CARD}>
          {keys.data.map((key) => (
            <li key={key.id}>
              <SettingsRow
                leading={<RowTile icon={KeyRound} />}
                title={key.name}
                detail={`${key.prefix}… · ${lastUsed(key)}`}
                actions={
                  <Button
                    ref={(element: HTMLButtonElement | null) => {
                      if (element) {
                        revokeButtons.current.set(key.id, element);
                      } else {
                        revokeButtons.current.delete(key.id);
                      }
                    }}
                    variant={desktop ? "outline" : "ghost"}
                    className={desktop ? DESKTOP_ROW_ACTION : REVOKE_PHONE}
                    aria-label={`Revoke ${key.name}`}
                    // Fire-and-forget is safe: handleRevoke catches every failure.
                    onClick={() => void handleRevoke(key, keys.data.length > 1)}
                  >
                    Revoke
                  </Button>
                }
              />
            </li>
          ))}
        </ul>
      )}
      {dialog}
    </div>
  );
}
