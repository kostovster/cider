import { useRef, useState } from "react";

import { copyToClipboard } from "@/lib/clipboard";

const COPIED_MS = 2000;

/** A copy button's state: `copied` for 2 s after each copy, `failed` once the browser refused one. */
export function useCopy(value: string): {
  copied: boolean;
  failed: boolean;
  copy: () => Promise<void>;
} {
  const [copied, setCopied] = useState(false);
  const [failed, setFailed] = useState(false);
  const ending = useRef<number | undefined>(undefined);
  const copy = async () => {
    if (await copyToClipboard(value)) {
      window.clearTimeout(ending.current);
      setCopied(true);
      ending.current = window.setTimeout(() => setCopied(false), COPIED_MS);
    } else {
      setFailed(true);
    }
  };
  return { copied, failed, copy };
}
