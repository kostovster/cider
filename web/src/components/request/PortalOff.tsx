import { Inbox } from "lucide-react";

import { EmptyState } from "@/components/primitives/empty-state";

/** What a guest reads while the owner has not set up where the portal's titles come from. */
export function PortalOff() {
  return (
    <EmptyState
      icon={Inbox}
      title="Requests aren't set up yet"
      description="Ask whoever runs cider."
    />
  );
}
