import { useContext, type ReactNode } from "react";
import { createPortal } from "react-dom";

import { PhoneHeaderSlot } from "@/routes/admin/settings/phone-header-slot";

/** Puts `children` (a 44 px icon button) in the phone header beside the page's title. */
export function PhoneHeaderAction({ children }: { children: ReactNode }) {
  const slot = useContext(PhoneHeaderSlot);
  return slot === null ? null : createPortal(children, slot);
}
