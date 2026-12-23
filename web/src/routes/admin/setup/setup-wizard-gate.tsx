import type { ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";

import { lazyPart, useLazyPart } from "@/lib/lazyPart";
import { queries } from "@/lib/queries";

const CLIENT_POLL_MS = 3_000;

const wizardPart = lazyPart(
  async () => (await import("@/routes/admin/setup/setup-wizard")).SetupWizard,
);

/**
 * The first-run guide in place of `children` until it is finished or skipped; `phoneActions`
 * stand in its header below `lg`. A reader the setup status refuses gets `children`.
 */
export function SetupWizardGate({
  children,
  phoneActions,
}: {
  children: ReactNode;
  phoneActions?: ReactNode;
}) {
  const { data: status } = useQuery({
    ...queries.setupStatus(),
    // A client added a moment ago counts once cider has read it.
    refetchInterval: ({ state }) =>
      state.data?.completed_at === null && !state.data.has_download_client ? CLIENT_POLL_MS : false,
  });

  // A failed re-read keeps the guide, and the dialog open in it: saving a key restarts cider.
  const settingUp = status !== undefined && status.completed_at == null;
  const SetupWizard = useLazyPart(wizardPart, settingUp);
  if (!settingUp || SetupWizard === null) {
    return <>{children}</>;
  }
  return <SetupWizard status={status} phoneActions={phoneActions} />;
}
