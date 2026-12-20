import { createContext } from "react";

/** Where a settings page's phone header holds its action; `null` outside one. */
export const PhoneHeaderSlot = createContext<HTMLElement | null>(null);
