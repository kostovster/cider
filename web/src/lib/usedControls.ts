const CONTROL =
  'a[href], button, input, select, textarea, summary, [role="menuitem"], [role="option"], [tabindex="0"]';

interface Use {
  readonly control: HTMLElement;
  readonly path: string;
}

let uses: Use[] = [];

function record({ target }: Event) {
  const control = target instanceof Element ? outsideMenus(target.closest(CONTROL)) : null;
  if (control === null) {
    return;
  }
  uses = uses.filter((use) => use.control.isConnected && use.control !== control);
  uses.push({ control, path: window.location.pathname });
}

// A menu is gone by the time what it opened closes; the button that opened it is not.
function outsideMenus(control: Element | null): HTMLElement | null {
  const opener = control?.closest('[role="menu"]')?.getAttribute("aria-labelledby");
  if (opener) {
    return outsideMenus(document.getElementById(opener));
  }
  return control instanceof HTMLElement ? control : null;
}

// Safari gives a tapped button no focus, so a click counts as well.
document.addEventListener("focusin", record, true);
document.addEventListener("click", record, true);

/**
 * A dialog's `onCloseAutoFocus`: unless the caller's own prevents it or something else has
 * the focus by then, it goes, without scrolling, to the control of this page used last that
 * is still on it, which is what opened the dialog; for an item of a menu, the button that
 * opened the menu. On a page opened from the dialog, and one where nothing was used yet, it
 * goes to the page's title.
 */
export function returningFocus(own?: (event: Event) => void): (event: Event) => void {
  return (event) => {
    own?.(event);
    const lost = document.activeElement === null || document.activeElement === document.body;
    if (!event.defaultPrevented && lost && [...usedHere(), pageTitle()].some(takesFocus)) {
      event.preventDefault();
    }
  };
}

function usedHere(): HTMLElement[] {
  const here = window.location.pathname;
  if (uses.at(-1)?.path !== here) {
    return [];
  }
  return uses
    .filter(({ control, path }) => path === here && control.isConnected)
    .map(({ control }) => control)
    .reverse();
}

function pageTitle(): HTMLElement | null {
  return document.querySelector("h1");
}

function takesFocus(element: HTMLElement | null): boolean {
  element?.focus({ preventScroll: true });
  return element !== null && document.activeElement === element;
}
