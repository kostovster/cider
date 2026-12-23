import { useEffect, useState, type KeyboardEvent } from "react";

/**
 * What Enter does beyond cmdk's own: held down it runs nothing, on a button it presses that,
 * and pressed before the library is `settled` it runs `leader` once it is, unless that
 * `failed` or `forget` was called meanwhile.
 */
export function useEnterKey({
  settled,
  failed,
  leader,
}: {
  settled: boolean;
  failed: boolean;
  leader: { readonly run: () => void } | undefined;
}) {
  const [entered, setEntered] = useState(false);
  useEffect(() => {
    if (!entered || !settled) {
      return;
    }
    setEntered(false);
    if (!failed) {
      leader?.run();
    }
  }, [entered, settled, failed, leader]);

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) {
      return;
    }
    const control =
      event.target instanceof Element ? event.target.closest<HTMLElement>("a, button") : null;
    if (event.repeat) {
      event.preventDefault();
    } else if (control !== null) {
      // cmdk would take the key for its selected row.
      event.preventDefault();
      control.click();
    } else if (!settled) {
      event.preventDefault();
      setEntered(true);
    }
  };
  return { onKeyDown, forget: () => setEntered(false) };
}
