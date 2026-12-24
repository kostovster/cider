import { useMatch } from "react-router";

import { Skeleton } from "@/components/ui/skeleton";
import { PORTAL_ROOT } from "@/lib/pages";
import { SignedOutShell } from "@/routes/request/signed-out-shell";

/** A portal page's silhouette while cider asks who the visitor is. */
export function IdentitySkeleton() {
  return (
    <div className="mx-auto flex max-w-md flex-col gap-3 p-6" aria-busy="true">
      <Skeleton className="h-8 w-full" />
      <Skeleton className="h-8 w-full" />
    </div>
  );
}

/** The portal while its part of the app is on its way, as it looks until it knows its visitor. */
export function PortalSkeleton() {
  const signIn = useMatch(PORTAL_ROOT);
  return signIn === null ? (
    <SignedOutShell>
      <IdentitySkeleton />
    </SignedOutShell>
  ) : (
    <main className="min-h-dvh" aria-busy="true" />
  );
}
