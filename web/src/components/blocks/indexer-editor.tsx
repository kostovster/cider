import { Controller } from "react-hook-form";
import { Rss } from "lucide-react";

import { INDEXER_AUTH_KINDS, INDEXER_KINDS } from "@/components/blocks/connection-editor-schema";
import {
  ConnectionEditorDialog,
  ConnectionPaneFoot,
  PaneSecret,
  StoredKind,
} from "@/components/blocks/connection-pane";
import {
  useIndexerEditor,
  type IndexerEditorState,
} from "@/components/blocks/indexer-editor-state";
import { TextField } from "@/components/blocks/text-field";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Form,
  FormControl,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

// Newznab groups a thousand-block under its `N000` parent (2000 Movies, …).
const NEWZNAB_GROUP_SIZE = 1000;

// The Newznab codes each media type writes: the children `IndexerCategory` models for that block, and deliberately NOT the `N000` group parent.
// Children rather than the parent, because the tracker adapters translate by enum variant and a parent is `IndexerCategory::Other`, where apibay matches nothing and the indexer returns empty with no error.
const MEDIA_CATEGORIES: ReadonlyArray<{
  readonly block: number;
  readonly codes: readonly string[];
  readonly label: string;
}> = [
  { block: 2, codes: ["2010", "2040", "2045", "2050"], label: "Movies" },
  { block: 5, codes: ["5040", "5045", "5070"], label: "TV" },
  { block: 3, codes: ["3010", "3040"], label: "Music" },
];

// Every code the picker itself writes; anything else is operator-set.
const PICKER_CODES = new Set(MEDIA_CATEGORIES.flatMap((media) => media.codes));

// Deliberately stricter than `Number()`, which accepts `"2e3"`, `" 2000 "` and `"0x7d0"` — a stored code is a Newznab digit string, and quietly reinterpreting anything else would put a code in a block it does not belong to.
function blockOf(code: string): number | null {
  return /^\d+$/.test(code) && Number(code) > 0
    ? Math.floor(Number(code) / NEWZNAB_GROUP_SIZE)
    : null;
}

// A box is checked when ANY stored code falls in its block, not when a specific code is present — real trackers are configured with children only (a music tracker at `3010`/`3040`), and exact matching would show it as carrying nothing.
function CategoryPicker({
  value,
  onChange,
}: {
  value: string[];
  onChange: (next: string[]) => void;
}) {
  const operatorSet = value.filter((code) => !PICKER_CODES.has(code));

  const handleToggle = (media: (typeof MEDIA_CATEGORIES)[number], checked: boolean) => {
    // Unticking drops the whole block, INCLUDING those codes — leaving them would keep the orchestrator fanning TV searches at an indexer the UI shows as not carrying TV.
    if (!checked) {
      onChange(value.filter((code) => blockOf(code) !== media.block));
      return;
    }
    const missing = media.codes.filter((code) => !value.includes(code));
    onChange([...value, ...missing]);
  };

  return (
    <fieldset className="flex flex-col gap-1.5 lg:col-span-2">
      <legend className="mb-1.5 text-body font-medium">Searched for</legend>
      <div className="flex flex-wrap items-center gap-x-6">
        {MEDIA_CATEGORIES.map((media) => (
          <label
            key={media.label}
            className="inline-flex min-h-11 items-center gap-2 pr-2 lg:min-h-9"
          >
            <Checkbox
              checked={value.some((code) => blockOf(code) === media.block)}
              onCheckedChange={(checked) => handleToggle(media, checked === true)}
              aria-label={media.label}
            />
            <span className="text-body-m lg:text-body">{media.label}</span>
          </label>
        ))}
      </div>
      {operatorSet.length > 0 ? (
        <p className="text-small text-muted-foreground">
          Also set via the API: <span className="font-mono">{operatorSet.join(", ")}</span>
          {" — cleared if you untick their media type."}
        </p>
      ) : null}
    </fieldset>
  );
}

function kindLabel(kind: string): string {
  return INDEXER_KINDS.find((k) => k.value === kind)?.label ?? kind;
}

function IndexerFields({ editor }: { editor: IndexerEditorState }) {
  const { form } = editor;
  const stored = editor.target?.stored;
  const authKind = form.watch("authKind");
  const kind = form.watch("kind");
  const currentAuthKind = form.watch("currentAuthKind");
  const isSoulseek = kind === "soulseek";
  const hasSecret = stored !== undefined && stored.has_secret && authKind === currentAuthKind;

  const handleKindChange = (next: string) => {
    // Soulseek authenticates only by API key; lock it so the hidden auth
    // selector cannot leave a stale kind behind.
    if (next === "soulseek") {
      form.setValue("authKind", "api_key");
    }
  };

  return (
    <div className="grid gap-4 lg:grid-cols-2">
      {stored === undefined ? (
        <FormField
          control={form.control}
          name="kind"
          render={({ field }) => (
            <FormItem>
              <FormLabel>Type</FormLabel>
              <Select
                value={field.value}
                onValueChange={(next) => {
                  field.onChange(next);
                  handleKindChange(next);
                }}
              >
                <FormControl>
                  <SelectTrigger ref={field.ref} className="w-full">
                    <SelectValue placeholder="Choose the indexer type" />
                  </SelectTrigger>
                </FormControl>
                <SelectContent>
                  {INDEXER_KINDS.map((k) => (
                    <SelectItem key={k.value} value={k.value}>
                      {k.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : (
        <StoredKind label={kindLabel(stored.kind)} />
      )}
      <TextField control={form.control} name="name" label="Name" placeholder="zamunda" />
      <TextField
        control={form.control}
        name="url"
        label="Address"
        placeholder="https://"
        className="font-mono"
      />
      {!isSoulseek ? (
        <FormField
          control={form.control}
          name="authKind"
          render={({ field }) => (
            <FormItem>
              <FormLabel>Sign-in</FormLabel>
              <Select value={field.value} onValueChange={field.onChange}>
                <FormControl>
                  <SelectTrigger className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                </FormControl>
                <SelectContent>
                  {INDEXER_AUTH_KINDS.map((k) => (
                    <SelectItem key={k.value} value={k.value}>
                      {k.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : null}
      {authKind === "api_key" ? (
        <Controller
          control={form.control}
          name="key"
          render={({ field, fieldState }) => (
            <PaneSecret
              fieldRef={field.ref}
              name="key"
              label="API key"
              hasSecret={hasSecret}
              value={field.value}
              onChange={field.onChange}
              error={fieldState.error?.message}
            />
          )}
        />
      ) : null}
      {authKind === "session_cookie" || authKind === "captcha_gated_cookie" ? (
        <Controller
          control={form.control}
          name="cookie"
          render={({ field, fieldState }) => (
            <PaneSecret
              fieldRef={field.ref}
              name="cookie"
              label={authKind === "captcha_gated_cookie" ? "Provisioned cookie" : "Session cookie"}
              hasSecret={hasSecret}
              value={field.value}
              onChange={field.onChange}
              error={fieldState.error?.message}
            />
          )}
        />
      ) : null}
      {authKind === "form_login" ? (
        <>
          <TextField
            control={form.control}
            name="username"
            label="Username"
            autoComplete="off"
            className="font-mono"
          />
          <Controller
            control={form.control}
            name="password"
            render={({ field, fieldState }) => (
              <PaneSecret
                fieldRef={field.ref}
                name="password"
                label="Password"
                hasSecret={hasSecret}
                value={field.value}
                onChange={field.onChange}
                error={fieldState.error?.message}
              />
            )}
          />
        </>
      ) : null}
      {!isSoulseek ? (
        <Controller
          control={form.control}
          name="categories"
          render={({ field }) => <CategoryPicker value={field.value} onChange={field.onChange} />}
        />
      ) : null}
    </div>
  );
}

/**
 * The indexer the editor holds, its fields with Test and its verdict, Cancel
 * and Save, as a form of its own: an Edit pane's body, or the setup wizard's
 * dialog's.
 */
export function IndexerPane({
  editor,
  satOut = false,
}: {
  editor: IndexerEditorState;
  /** Whether the stored indexer sits out, so a passing Test also says it is back. */
  satOut?: boolean;
}) {
  const stored = editor.target?.stored;
  return (
    <Form {...editor.form}>
      {/* handleSave never rejects: a refused save shows in the foot. */}
      <form onSubmit={(event) => void editor.handleSave(event)} className="flex flex-col gap-4">
        <IndexerFields editor={editor} />
        <ConnectionPaneFoot
          url={editor.form.watch("url")}
          testing={editor.testing}
          saving={editor.saving}
          verdict={editor.verdict}
          error={editor.error}
          passed="Answered"
          passedNote={satOut ? "back in searches" : undefined}
          submitLabel={stored === undefined ? "Add indexer" : "Save"}
          // handleTest never rejects: a failed probe is the verdict it shows.
          onTest={() => void editor.handleTest()}
          onAllowed={() => void editor.handleAllowed()}
          onCancel={editor.requestClose}
        />
      </form>
    </Form>
  );
}

/**
 * The setup wizard's Add indexer dialog: a new indexer's pane in a dialog,
 * registered under the wizard's guard id so it never claims the settings page's.
 */
export function IndexerEditor({
  open,
  onOpenChange,
  onSaved,
  guardId,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSaved: () => void;
  guardId: GuardId;
}) {
  const editor = useIndexerEditor({
    guardId: () => guardId,
    idle: { seed: "new" },
    onSaved,
    onClosed: () => onOpenChange(false),
  });
  return (
    <ConnectionEditorDialog
      open={open}
      editor={editor}
      title={
        <>
          <Rss className="size-[18px] text-link" strokeWidth={2} aria-hidden />
          Add indexer
        </>
      }
      titleClassName="flex items-center gap-2.5 text-[15px]"
    >
      <IndexerPane editor={editor} />
    </ConnectionEditorDialog>
  );
}
