import { useId, useState, type ComponentProps, type ReactNode, type Ref } from "react";
import { Plug } from "lucide-react";

import { HomeNetworkAsk } from "@/components/blocks/home-network-ask";
import { SecretField } from "@/components/blocks/secret-field";
import { StatusChip } from "@/components/primitives/status-chip";
import { DESKTOP_ROW_ACTION, PHONE_WIDE_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useLayout } from "@/hooks/useLayout";
import { asksForHome, type ProbeResult } from "@/lib/normalizeProbe";
import { factChip, probeChip } from "@/lib/status";
import { cn } from "@/lib/utils";
import { SavedPill } from "@/routes/admin/settings/connection-rows";

/**
 * A credential in an editor: a stored one reads Saved with Replace, which opens
 * the field; a blank field keeps the stored secret.
 */
export function PaneSecret({
  name,
  label,
  hasSecret,
  value,
  onChange,
  error,
  fieldRef,
}: {
  name: string;
  label: string;
  hasSecret: boolean;
  value: string;
  onChange: (value: string) => void;
  error?: string | undefined;
  fieldRef: Ref<HTMLInputElement>;
}) {
  const [replacing, setReplacing] = useState(false);
  if (hasSecret && !replacing && value === "") {
    return (
      <div className="flex flex-col gap-1.5">
        <span className="text-body font-medium">{label}</span>
        <div className="flex items-center gap-2">
          <SavedPill />
          <Button
            type="button"
            variant="outline"
            className="max-lg:h-11"
            aria-label={`Replace ${label}`}
            onClick={() => setReplacing(true)}
          >
            Replace
          </Button>
        </div>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-1">
      <SecretField
        ref={fieldRef}
        name={name}
        label={label}
        hasSecret={hasSecret}
        value={value}
        onChange={onChange}
      />
      {/* A stored secret is never missing: such an error is left from an address since typed back. */}
      {error && !hasSecret ? <p className="text-small text-destructive">{error}</p> : null}
    </div>
  );
}

/**
 * What an slskd's address and key are for, above where they are typed: a new one is added as a
 * source and a download client at once, and an edit of one that is both changes both.
 */
export function SlskdNote({ isNew }: { isNew: boolean }) {
  return (
    <p className="text-small text-muted-foreground lg:col-span-2">
      {isNew
        ? "Sets slskd up as a source and as a download client."
        : "This slskd is a source and a download client. A new address or key changes both."}
    </p>
  );
}

interface ConnectionPaneFootProps {
  /** The address as typed, which the home network's question names. */
  readonly url: string;
  readonly testing: boolean;
  /** Whether the Test running is an add's, which its own button says. */
  readonly adding: boolean;
  readonly saving: boolean;
  readonly verdict: ProbeResult | null;
  /** A refused save's message, above the buttons. */
  readonly error: string | null;
  /** The word a passing Test reads: Answered, Connected. */
  readonly passed: string;
  /** Said after a passing verdict: "back in searches" for a source that sat out. */
  readonly passedNote?: string | undefined;
  readonly submitLabel: string;
  /** Adds a new connection whose Test failed; `null` while there is no such verdict. */
  readonly onAddAnyway: (() => Promise<void>) | null;
  readonly onTest: () => void;
  /** Runs once the operator allowed the home network that refused the address. */
  readonly onAllowed: () => void;
  readonly onCancel: () => void;
}

function Verdict({
  testing,
  adding,
  verdict,
  passed,
  passedNote,
}: Pick<ConnectionPaneFootProps, "testing" | "adding" | "verdict" | "passed" | "passedNote">) {
  if (testing) {
    return (
      <span role="status" className={cn("text-small text-muted-foreground", adding && "sr-only")}>
        Testing…
      </span>
    );
  }
  if (verdict === null) {
    return <span role="status" />;
  }
  return (
    <span role="status" className="min-w-0 text-small">
      <StatusChip
        variant="line"
        status={verdict.ok ? factChip("available", passed) : probeChip(verdict)}
      />
      {verdict.ok && passedNote ? (
        <span className="text-muted-foreground"> · {passedNote}</span>
      ) : null}
      {!verdict.ok && verdict.detail ? (
        <span className="mt-0.5 block break-words text-muted-foreground">{verdict.detail}</span>
      ) : null}
    </span>
  );
}

/**
 * An editor pane's foot: Test and its verdict, then Cancel and Save, which save
 * the connection on its own; a refused save's message and, from `lg`, a failed
 * Test's reason sit above them, and so does the question to allow the home
 * network, in the verdict's place. After a failed Test of a new connection Add
 * anyway stands beside them.
 */
export function ConnectionPaneFoot({
  url,
  testing,
  adding,
  saving,
  verdict,
  error,
  passed,
  passedNote,
  submitLabel,
  onAddAnyway,
  onTest,
  onAllowed,
  onCancel,
}: ConnectionPaneFootProps) {
  const layout = useLayout();
  const asks = asksForHome(verdict);
  const test = (
    <Button
      type="button"
      variant="outline"
      className={layout === "desktop" ? DESKTOP_ROW_ACTION : PHONE_WIDE_ACTION}
      disabled={testing || saving}
      onClick={onTest}
    >
      <Plug aria-hidden />
      Test
    </Button>
  );
  const verdictLine = (
    <Verdict
      testing={testing}
      adding={adding}
      verdict={asks ? null : verdict}
      passed={passed}
      passedNote={passedNote}
    />
  );
  // A failure's reason needs the pane's width, which the buttons share with a pass.
  const reasoned = !testing && !asks && verdict?.ok === false && verdict.detail !== undefined;
  // Side by side at equal widths, under each other where enlarged text leaves no room.
  const button = layout === "desktop" ? DESKTOP_ROW_ACTION : "h-11 flex-1 text-body-m";
  const addAnyway =
    onAddAnyway === null ? null : (
      <Button
        type="button"
        variant="outline"
        className={layout === "desktop" ? DESKTOP_ROW_ACTION : PHONE_WIDE_ACTION}
        disabled={saving}
        // onAddAnyway never rejects: a refused save shows above the buttons.
        onClick={() => void onAddAnyway()}
      >
        Add anyway
      </Button>
    );
  const buttons = (
    <div className={cn("flex shrink-0 items-center gap-2", layout === "phone" && "flex-wrap")}>
      <Button
        type="button"
        variant="outline"
        className={button}
        disabled={saving}
        onClick={onCancel}
      >
        Cancel
      </Button>
      {layout === "desktop" ? addAnyway : null}
      <Button type="submit" className={button} disabled={saving || adding}>
        {submitLabel}
      </Button>
    </div>
  );
  return (
    <div className="flex flex-col gap-3">
      {error ? (
        <p role="alert" className="text-small text-status-failed">
          {error}
        </p>
      ) : null}
      {asks ? <HomeNetworkAsk url={url} onAllowed={onAllowed} /> : null}
      {layout === "desktop" ? (
        <>
          {reasoned ? verdictLine : null}
          <div className="flex items-start justify-between gap-4">
            <div className="flex min-w-0 items-center gap-3">
              {test}
              {reasoned ? null : verdictLine}
            </div>
            {buttons}
          </div>
        </>
      ) : (
        <>
          {test}
          {verdictLine}
          {buttons}
          {addAnyway}
        </>
      )}
    </div>
  );
}

/**
 * The setup wizard's dialog around a new connection's pane: closing asks before it drops the
 * pane's edits. With no `description` the dialog has none.
 */
export function ConnectionEditorDialog({
  open,
  editor,
  title,
  titleClassName,
  description,
  children,
}: {
  open: boolean;
  editor: {
    requestClose: () => void;
    dialogContentProps: ComponentProps<typeof DialogContent>;
    discardDialog: ReactNode;
  };
  title: ReactNode;
  titleClassName?: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(next) => {
          if (!next) {
            editor.requestClose();
          }
        }}
      >
        <DialogContent
          scrollBody
          {...(description === undefined ? { "aria-describedby": undefined } : {})}
          {...editor.dialogContentProps}
        >
          <DialogHeader>
            <DialogTitle className={titleClassName}>{title}</DialogTitle>
            {description === undefined ? null : (
              <DialogDescription className="sr-only">{description}</DialogDescription>
            )}
          </DialogHeader>
          <DialogBody>{children}</DialogBody>
        </DialogContent>
      </Dialog>
      {editor.discardDialog}
    </>
  );
}

/** A stored connection's kind, which cannot change, read-only from `lg`. */
export function StoredKind({ label }: { label: string }) {
  return (
    <div className="flex flex-col gap-1.5 max-lg:hidden">
      <span className="text-body font-medium">Type</span>
      <span className="flex min-h-9 items-center text-body">{label}</span>
    </div>
  );
}

/** A new connection's pane at its card's foot, a group named by its `title`. */
export function NewConnectionPane({ title, children }: { title: string; children: ReactNode }) {
  const titleId = useId();
  return (
    <div role="group" aria-labelledby={titleId} className="flex flex-col gap-4 p-4 lg:pl-16">
      <h3 id={titleId} className="text-body-m font-medium lg:text-body">
        {title}
      </h3>
      {children}
    </div>
  );
}
