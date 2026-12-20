import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";

import { SignInForm, SignInScreen, SignInUnreachable } from "@/components/blocks/sign-in-form";
import type { SignInValues } from "@/components/blocks/sign-in-form";
import { Skeleton } from "@/components/ui/skeleton";
import { api, ApiError } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

const FORBIDDEN = 403;
const ADMIN_EXISTS = "admin_exists";
const UNCONFIRMED_MESSAGE = "We couldn't confirm your session after sign-in.";

function bootstrapRefusal(error: ApiError): string {
  if (error.code === ADMIN_EXISTS) return "An admin account already exists. Sign in instead.";
  if (error.status === FORBIDDEN)
    return "Could not create the admin account. Check the setup token.";
  return error.message;
}

export interface LoginScreenProps {
  /** Called once a session cookie has been minted (login or bootstrap). */
  onAuthenticated?: () => void;
  /**
   * Whether the parent is still resolving identity after `onAuthenticated`. A settled
   * `false` while this screen is still mounted after a sign-in means the session did not
   * confirm.
   */
  identityVerifying?: boolean;
}

function LoginPending() {
  return (
    <SignInScreen heading={<Skeleton className="h-7 w-48" />}>
      <div className="flex flex-col gap-4" data-testid="login-skeleton" aria-hidden>
        <Skeleton className="h-11 w-full lg:h-9" />
        <Skeleton className="h-11 w-full lg:h-9" />
        <Skeleton className="h-11 w-full lg:h-9" />
      </div>
    </SignInScreen>
  );
}

function useCreateAdmin(onAdminExists: () => void) {
  const queryClient = useQueryClient();
  return async (values: SignInValues) => {
    try {
      await api.bootstrap(values);
    } catch (error) {
      if (error instanceof ApiError && error.code === ADMIN_EXISTS) {
        onAdminExists();
        // invalidateQueries never rejects; a failed refetch shows in that query's own error state.
        void queryClient.invalidateQueries({ queryKey: queryKeys.bootstrapStatus() });
      }
      throw error;
    }
  };
}

function AdminSignIn({
  needed,
  onAuthenticated,
  identityVerifying,
}: LoginScreenProps & { needed: boolean }) {
  const [signedIn, setSignedIn] = useState(false);
  const [adminExists, setAdminExists] = useState(false);
  const createAdmin = useCreateAdmin(() => setAdminExists(true));
  const firstRun = needed && !adminExists && !signedIn;

  return (
    <SignInScreen heading={firstRun ? "Create your admin account" : "Sign in to cider"}>
      {firstRun ? (
        <p className="-mt-3 mb-6 text-body text-muted-foreground">
          First run: set the admin credentials, then paste the one-time setup token from the ciderd
          startup log.
        </p>
      ) : null}
      <SignInForm
        setup={firstRun}
        submit={
          firstRun ? createAdmin : ({ username, password }) => api.login({ username, password })
        }
        onSignedIn={() => {
          setSignedIn(true);
          onAuthenticated?.();
        }}
        refusal={firstRun ? bootstrapRefusal : undefined}
        failure={signedIn && identityVerifying === false ? UNCONFIRMED_MESSAGE : undefined}
      />
    </SignInScreen>
  );
}

/**
 * The admin sign-in screen: the sign-in form, or on first run the create-admin form that
 * also takes the one-time setup token from the startup log.
 */
export function LoginScreen(props: LoginScreenProps = {}) {
  const status = useQuery({
    queryKey: queryKeys.bootstrapStatus(),
    queryFn: ({ signal }) => api.bootstrapStatus(signal),
    retry: false,
  });

  if (status.isPending) return <LoginPending />;
  if (status.isError) {
    return (
      <SignInScreen heading="Sign in to cider">
        {/* refetch never rejects; a failure renders this state again. */}
        <SignInUnreachable onRetry={() => void status.refetch()} />
      </SignInScreen>
    );
  }
  return <AdminSignIn {...props} needed={status.data.needed} />;
}
