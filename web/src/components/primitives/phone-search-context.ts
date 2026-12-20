import { createContext } from "react";

/** Opens the global search; where none is provided, no phone search button renders. */
export const PhoneSearchContext = createContext<(() => void) | null>(null);
