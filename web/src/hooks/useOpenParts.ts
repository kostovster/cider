import { useSearchParams } from "react-router";

const OPEN_PARAM = "open";
const SEPARATOR = ",";

export interface OpenParts {
  readonly isOpen: (part: string) => boolean;
  readonly setOpen: (part: string, open: boolean) => void;
}

/**
 * The parts of a page its reader opened, named in the address (`?open=Single,Ep`) and written
 * with `replace`, so the page has them open when it is gone back to. A name holds no comma.
 */
export function useOpenParts(): OpenParts {
  const [params, setParams] = useSearchParams();
  const setOpen = (part: string, open: boolean) =>
    setParams(
      (current) => {
        const written = new URLSearchParams(current);
        const parts = partsOf(current).filter((other) => other !== part);
        if (open) {
          parts.push(part);
        }
        if (parts.length === 0) {
          written.delete(OPEN_PARAM);
        } else {
          written.set(OPEN_PARAM, parts.join(SEPARATOR));
        }
        return written;
      },
      { replace: true },
    );
  const opened = partsOf(params);
  return { isOpen: (part) => opened.includes(part), setOpen };
}

function partsOf(params: URLSearchParams): string[] {
  return (params.get(OPEN_PARAM) ?? "").split(SEPARATOR).filter((part) => part !== "");
}
