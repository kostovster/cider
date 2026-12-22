import { useEffect } from "react";

/** Names the browser tab after the page: `<page> · cider`. */
export function usePageTitle(page: string): void {
  useEffect(() => {
    document.title = `${page} · cider`;
  }, [page]);
}
