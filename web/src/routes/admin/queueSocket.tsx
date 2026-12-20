/* eslint-disable react-refresh/only-export-components -- a context module legitimately co-locates its provider component and the hook that reads it */
import { createContext, useContext, type ReactNode } from "react";

import { useQueueSocket, type QueueSocket } from "@/lib/ws";

const QueueSocketContext = createContext<QueueSocket | null>(null);

export function QueueSocketProvider({
  children,
  enabled = true,
}: {
  children: ReactNode;
  enabled?: boolean;
}) {
  const socket = useQueueSocket(enabled);
  return <QueueSocketContext.Provider value={socket}>{children}</QueueSocketContext.Provider>;
}

export function useQueueContext(): QueueSocket {
  const ctx = useContext(QueueSocketContext);
  if (ctx === null) {
    throw new Error("useQueueContext must be used within a QueueSocketProvider");
  }
  return ctx;
}
