/**
 * Reveal-once step for dialogs that mint a secret (an API key). The
 * secret is shown exactly once, so once it is on screen the dialog must not be
 * dismissable by accident: callers spread `revealLockProps` onto
 * `DialogContent` during the reveal step (no X, Esc and outside clicks are
 * swallowed) and ignore `onOpenChange(false)` while it shows. The primary
 * "I've saved it" button is then the only way out.
 */
import { RevealRow } from "@/components/blocks/reveal-row";
import { Button } from "@/components/ui/button";
import { DialogFooter } from "@/components/ui/dialog";

export interface RevealOnceStepProps {
  /** e.g. "API key". */
  secretLabel: string;
  secret: string;
  /** The only way out of the reveal step. */
  onAcknowledge: () => void;
}

export function RevealOnceStep({ secretLabel, secret, onAcknowledge }: RevealOnceStepProps) {
  return (
    <>
      <RevealRow value={secret} label={secretLabel} />
      <DialogFooter>
        <Button type="button" onClick={onAcknowledge}>
          I&apos;ve saved it
        </Button>
      </DialogFooter>
    </>
  );
}

function preventDismiss(event: Event): void {
  event.preventDefault();
}

// eslint-disable-next-line react-refresh/only-export-components -- the lock props are part of the reveal step's contract and must travel with it
export const revealLockProps: {
  showCloseButton: false;
  onEscapeKeyDown: (e: KeyboardEvent) => void;
  onInteractOutside: (e: Event) => void;
} = {
  showCloseButton: false,
  onEscapeKeyDown: preventDismiss,
  onInteractOutside: preventDismiss,
};
