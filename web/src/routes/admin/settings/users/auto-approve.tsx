import { api, type UserView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { useAutosaveSwitch } from "@/hooks/useAutosaveSwitch";
import { SettingsSwitchRow, SwitchSaveStatus } from "@/components/blocks/settings-switch-row";
import { Switch } from "@/components/ui/switch";

function useAutoApprove(user: UserView) {
  const id = `user-${user.id}-auto-approve`;
  const label = `Auto-approve requests from ${user.username}`;
  const state = useAutosaveSwitch<UserView[]>({
    id,
    label,
    rowKey: queryKeys.users(),
    // `some`, not `find(...)!`: the cache can drop a deleted account one render
    // before the list that owns this row unmounts it.
    read: (users) => users.some((cached) => cached.id === user.id && cached.auto_approve),
    persist: {
      kind: "partial",
      write: (next) => api.updateUser(user.id, { auto_approve: next }),
    },
  });
  return { id, label, state };
}

export function AutoApproveInline({ user }: { user: UserView }) {
  const { id, label, state } = useAutoApprove(user);
  return (
    <div className="flex flex-col items-end gap-0.5">
      <div className="flex items-center gap-2.5">
        <label htmlFor={id} aria-hidden className="text-small">
          Auto-approve
        </label>
        <Switch
          id={id}
          checked={state.checked ?? false}
          disabled={state.disabled}
          onCheckedChange={state.onCheckedChange}
          aria-label={label}
        />
      </div>
      <SwitchSaveStatus state={state} quiet className="text-small" />
      {state.confirmDialog}
    </div>
  );
}

export function AutoApproveRow({ user, className }: { user: UserView; className?: string }) {
  const { id, state } = useAutoApprove(user);
  return (
    <div className={className}>
      <SettingsSwitchRow id={id} label="Auto-approve requests" state={state} />
    </div>
  );
}
