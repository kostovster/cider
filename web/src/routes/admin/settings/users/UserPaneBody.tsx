import { useId, useRef, useState } from "react";
import { Plus } from "lucide-react";

import type { UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Form } from "@/components/ui/form";
import { AutoApproveRow } from "@/routes/admin/settings/users/auto-approve";
import { KeyDialog } from "@/routes/admin/settings/users/KeyDialog";
import { useDeleteUser } from "@/routes/admin/settings/users/useDeleteUser";
import { UserFields } from "@/routes/admin/settings/users/user-form";
import { UserKeysList } from "@/routes/admin/settings/users/UserKeysList";
import type { UserEditor } from "@/routes/admin/settings/users/useUserEditor";
import { holdsKeys } from "@/routes/admin/settings/users/user-words";

export function UserPaneBody({ pane, user }: { pane: UserEditor; user: UserView | null }) {
  const [minting, setMinting] = useState(false);
  const keysId = useId();
  const formId = useId();
  const newKey = useRef<HTMLButtonElement>(null);
  // Only the fields sit in the form: the keys' Revoke and the dialogs it opens
  // must never submit the account.
  return (
    <div className="flex flex-col gap-4 px-4 pb-4 lg:pl-16">
      <Form {...pane.form}>
        <form id={formId} noValidate onSubmit={(event) => void pane.handleSave(event)}>
          <UserFields form={pane.form} editing={user} className="lg:grid-cols-2" />
        </form>
      </Form>
      {user !== null && isHousehold(user) ? <AutoApproveRow user={user} /> : null}
      {user !== null && holdsKeys(user) ? (
        <section aria-labelledby={`${keysId}-title`} className="flex flex-col gap-2">
          <h3 id={`${keysId}-title`} className="text-body font-medium">
            API keys
          </h3>
          {user.api_key_count === 0 ? null : (
            <UserKeysList id={keysId} user={user} revokedFocus={() => newKey.current} />
          )}
          <div className="flex items-center gap-3">
            {user.api_key_count === 0 ? (
              <span className="text-body text-muted-foreground">None</span>
            ) : null}
            <Button
              ref={newKey}
              type="button"
              variant="outline"
              className={DESKTOP_ROW_ACTION}
              onClick={() => setMinting(true)}
            >
              <Plus aria-hidden />
              New API key
            </Button>
          </div>
        </section>
      ) : null}
      {pane.error ? (
        <p role="alert" className="text-small text-status-failed">
          {pane.error}
        </p>
      ) : null}
      <div className="flex items-center justify-between gap-4">
        {user === null ? <span /> : <DeleteUserButton user={user} />}
        <div className="flex items-center gap-2">
          <Button
            type="button"
            variant="outline"
            className={DESKTOP_ROW_ACTION}
            disabled={pane.saving}
            onClick={pane.requestClose}
          >
            Cancel
          </Button>
          <Button type="submit" form={formId} className={DESKTOP_ROW_ACTION} disabled={pane.saving}>
            {user === null ? "Create user" : "Save changes"}
          </Button>
        </div>
      </div>
      {minting && user !== null ? (
        <KeyDialog user={user} onClose={() => setMinting(false)} />
      ) : null}
    </div>
  );
}

function DeleteUserButton({ user }: { user: UserView }) {
  const remove = useDeleteUser(user);
  return (
    <div className="flex min-w-0 flex-col items-start gap-1">
      <Button
        type="button"
        variant="ghost"
        className="h-9 px-0 text-body font-medium text-status-failed hover:bg-transparent hover:text-status-failed"
        disabled={remove.pending}
        // Fire-and-forget is safe: the delete catches every failure and shows it here.
        onClick={() => void remove.run()}
      >
        Delete user
      </Button>
      {remove.error ? (
        <RowError error={remove.error} fallback="Could not delete the user." />
      ) : null}
      {remove.dialog}
    </div>
  );
}
