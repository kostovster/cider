/* eslint-disable react-refresh/only-export-components -- a context module legitimately co-locates its provider component and the hook that reads it */
import { createContext, useContext, type ReactNode } from "react";

import type { QueueItemView } from "@/lib/api";
import { useQueueSocket } from "@/lib/ws";

const QueueSocketContext = createContext<QueueItemView[] | null | undefined>(undefined);

export function QueueSocketProvider({
  children,
  enabled = true,
}: {
  children: ReactNode;
  enabled?: boolean;
}) {
  const items = useQueueSocket(enabled);
  return <QueueSocketContext.Provider value={items}>{children}</QueueSocketContext.Provider>;
}

/** The download queue as last sent, `items` `null` until it is known. */
export function useQueueContext(): { items: QueueItemView[] | null } {
  const items = useContext(QueueSocketContext);
  if (items === undefined) {
    throw new Error("useQueueContext must be used within a QueueSocketProvider");
  }
  return { items };
}
