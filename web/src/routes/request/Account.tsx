import { useQueryClient } from "@tanstack/react-query";
import { LogOut } from "lucide-react";

import { AccountPanel } from "@/components/blocks/account-panel";
import { ContentContainer } from "@/components/primitives/content-container";
import { PageHeader } from "@/components/primitives/page-header";
import { Button } from "@/components/ui/button";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { useRequestIdentity } from "@/hooks/useRequestPortal";
import type { ChangePasswordRequest } from "@/lib/api";
import { PORTAL_ROOT } from "@/lib/pages";
import { RequestAuthError, requestApi } from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";
import { usePortalLogout } from "@/routes/request/logout";

const isAuthError = (err: unknown): boolean => err instanceof RequestAuthError;

/** The request portal's Account page, with Log out in its header. */
export function Account() {
  const queryClient = useQueryClient();
  const { user } = useRequestIdentity();
  const { logOut, pending } = usePortalLogout();
  useAnchorHighlight();

  if (user === undefined) {
    return null;
  }

  const changePassword = async (body: ChangePasswordRequest) => {
    try {
      await requestApi.changePassword(body);
    } catch (err) {
      // A wrong current password and an expired session both answer 401. Re-check
      // identity first: an expired session then reaches the login through
      // RequireRequestUser instead of reading as a wrong password.
      if (isAuthError(err)) {
        await queryClient.invalidateQueries({ queryKey: requestKeys.me(), exact: true });
      }
      throw err;
    }
  };

  return (
    <ContentContainer className="flex flex-col gap-6">
      <PageHeader
        title="Account"
        description="Your sign-in and preferences."
        actions={
          <Button
            variant="outline"
            className="text-foreground max-lg:h-11"
            onClick={logOut}
            disabled={pending}
          >
            <LogOut aria-hidden />
            Log out
          </Button>
        }
      />
      <AccountPanel
        username={user.username}
        role={user.role}
        changePassword={changePassword}
        isAuthError={isAuthError}
        loginPath={PORTAL_ROOT}
      />
    </ContentContainer>
  );
}
