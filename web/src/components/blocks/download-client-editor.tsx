import { useId, useRef, useState } from "react";
import { Controller, useFieldArray, useFormState, type Control } from "react-hook-form";
import { ChevronRight, Plus, Trash2 } from "lucide-react";

import { DOWNLOAD_CLIENT_KIND_VALUES, type DownloadClientKind } from "@/lib/connections";
import { cn } from "@/lib/utils";
import {
  DOWNLOAD_CLIENT_FORMS,
  leavesStoredAddress,
  secretAgain,
  toDownloadClientKind,
  type DownloadClientAuthKind,
  type DownloadClientFormValues,
} from "@/components/blocks/connection-editor-schema";
import {
  ConnectionEditorDialog,
  ConnectionPaneFoot,
  PaneSecret,
  SlskdNote,
  StoredKind,
} from "@/components/blocks/connection-pane";
import { submitWord } from "@/components/blocks/connection-editor";
import {
  useDownloadClientEditor,
  type DownloadClientEditorState,
} from "@/components/blocks/download-client-editor-state";
import { TextField } from "@/components/blocks/text-field";
import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { Button } from "@/components/ui/button";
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

const AUTH_LABELS: Record<DownloadClientAuthKind, string> = {
  subnet: "No password (local subnet)",
  password: "Username and password",
  api_key: "API key",
};

function PathMappingFields({
  control,
  kind,
}: {
  control: Control<DownloadClientFormValues>;
  kind: DownloadClientKind;
}) {
  const bodyId = useId();
  const addButton = useRef<HTMLButtonElement>(null);
  const { fields, append, remove } = useFieldArray({ control, name: "path_mappings" });
  const { errors } = useFormState({ control, name: "path_mappings" });
  const [folded, setFolded] = useState(true);
  const open = !folded || errors.path_mappings !== undefined;
  const client = DOWNLOAD_CLIENT_FORMS[kind].product;

  return (
    <div className="flex flex-col gap-3 border-t border-border pt-3 lg:col-span-2">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={bodyId}
        onClick={() => setFolded(open)}
        className="-ml-1 flex min-h-11 items-center gap-2 self-start rounded-md px-1 text-body font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring lg:min-h-8"
      >
        <ChevronRight
          aria-hidden
          className={cn(
            "size-4 text-muted-foreground transition-transform motion-reduce:transition-none",
            open && "rotate-90",
          )}
        />
        Path mappings <span className="font-normal text-muted-foreground">{fields.length}</span>
      </button>
      {open ? (
        <div id={bodyId} role="group" aria-label="Path mappings" className="flex flex-col gap-2">
          <p className="text-small text-muted-foreground">
            {`Only when ${client} sees its downloads under another path than cider.`}
          </p>
          {fields.length > 0 ? (
            <div className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] items-start gap-2">
              <span aria-hidden className="text-caption text-muted-foreground">
                {`${client}'s path`}
              </span>
              <span aria-hidden className="col-span-2 text-caption text-muted-foreground">
                cider&apos;s path
              </span>
              {fields.map((mapping, index) => (
                <div key={mapping.id} className="contents">
                  <TextField
                    control={control}
                    name={`path_mappings.${index}.remote`}
                    label={`${client}'s path ${index + 1}`}
                    labelClassName="sr-only"
                    placeholder="/downloads"
                    className="font-mono"
                  />
                  <TextField
                    control={control}
                    name={`path_mappings.${index}.local`}
                    label={`cider's path ${index + 1}`}
                    labelClassName="sr-only"
                    placeholder="/mnt/downloads"
                    className="font-mono"
                  />
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    className="size-11 lg:size-9"
                    aria-label={`Remove path mapping ${index + 1}`}
                    onClick={() => {
                      // The clicked button unmounts with its row; keep keyboard
                      // focus inside the repeater instead of dropping it.
                      addButton.current?.focus();
                      remove(index);
                    }}
                  >
                    <Trash2 className="size-4" aria-hidden />
                  </Button>
                </div>
              ))}
            </div>
          ) : null}
          <Button
            ref={addButton}
            type="button"
            variant="outline"
            className={cn("self-start", WRAPPING_ACTION)}
            onClick={() => append({ remote: "", local: "" })}
          >
            <Plus className="size-4" aria-hidden />
            Add mapping
          </Button>
        </div>
      ) : null}
    </div>
  );
}

function DownloadClientFields({ editor }: { editor: DownloadClientEditorState }) {
  const { form } = editor;
  const stored = editor.target?.stored;
  const kind = form.watch("kind");
  const authKind = form.watch("auth_kind");
  const storedAuthKind = form.watch("stored_auth_kind");
  const kindForm = DOWNLOAD_CLIENT_FORMS[kind];
  const asksSlskd = kind === "soulseek" && stored === undefined;
  const storesSecret = stored !== undefined && stored.has_password && authKind === storedAuthKind;
  const moved = leavesStoredAddress({
    url: form.watch("url"),
    stored_url: form.watch("stored_url"),
  });

  return (
    <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
      {stored === undefined && kindForm.hint !== null ? (
        <p className="text-small text-muted-foreground lg:col-span-2">{kindForm.hint}</p>
      ) : null}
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
                  const nextKind = toDownloadClientKind(next);
                  field.onChange(nextKind);
                  // The new kind starts on its own first auth mode, so a hidden
                  // Sign-in select never leaves a mode the kind cannot use, and
                  // credentials typed for the old kind never ride along.
                  form.setValue("auth_kind", DOWNLOAD_CLIENT_FORMS[nextKind].auth[0]);
                  if (["", kindForm.product].includes(form.getValues("name").trim())) {
                    form.setValue("name", DOWNLOAD_CLIENT_FORMS[nextKind].product);
                  }
                  form.setValue("username", "");
                  form.setValue("password", "");
                }}
              >
                <FormControl>
                  <SelectTrigger className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                </FormControl>
                <SelectContent>
                  {DOWNLOAD_CLIENT_KIND_VALUES.map((value) => (
                    <SelectItem key={value} value={value}>
                      {DOWNLOAD_CLIENT_FORMS[value].label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : (
        <StoredKind label={kindForm.label} />
      )}
      <TextField control={form.control} name="name" label="Name" />
      {asksSlskd || stored?.indexer_id != null ? <SlskdNote isNew={asksSlskd} /> : null}
      <TextField
        control={form.control}
        name="url"
        label="Address"
        placeholder={kindForm.urlPlaceholder}
        className="font-mono"
        description={
          storesSecret && moved
            ? secretAgain(authKind === "api_key" ? "API key" : "password")
            : undefined
        }
      />
      {kindForm.auth.length > 1 ? (
        <FormField
          control={form.control}
          name="auth_kind"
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
                  {kindForm.auth.map((mode) => (
                    <SelectItem key={mode} value={mode}>
                      {AUTH_LABELS[mode]}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <FormMessage />
            </FormItem>
          )}
        />
      ) : null}
      {authKind === "password" ? (
        <TextField
          control={form.control}
          name="username"
          label="Username"
          autoComplete="off"
          className="font-mono"
        />
      ) : null}
      {authKind !== "subnet" ? (
        <Controller
          control={form.control}
          name="password"
          render={({ field, fieldState }) => (
            <PaneSecret
              fieldRef={field.ref}
              name="password"
              label={authKind === "api_key" ? "API key" : "Password"}
              hasSecret={storesSecret && !moved}
              value={field.value}
              onChange={field.onChange}
              error={fieldState.error?.message}
            />
          )}
        />
      ) : null}
      {kindForm.downloadsDir !== null ? (
        <TextField
          control={form.control}
          name="downloads_dir"
          label="Downloads directory"
          placeholder="/downloads"
          className="font-mono"
          description={kindForm.downloadsDir}
        />
      ) : null}
      <PathMappingFields control={form.control} kind={kind} />
    </div>
  );
}

/**
 * The client the editor holds, its fields with Test and its verdict, Cancel
 * and Save, as a form of its own: an Edit pane's body, or the setup wizard's
 * dialog's.
 */
export function DownloadClientPane({ editor }: { editor: DownloadClientEditorState }) {
  return (
    <Form {...editor.form}>
      {/* handleSave never rejects: a refused save shows in the foot. */}
      <form onSubmit={(event) => void editor.handleSave(event)} className="flex flex-col gap-4">
        <DownloadClientFields editor={editor} />
        <ConnectionPaneFoot
          url={editor.form.watch("url")}
          testing={editor.testing}
          adding={editor.adding}
          saving={editor.saving}
          verdict={editor.verdict}
          error={editor.error}
          passed="Connected"
          submitLabel={submitWord(editor, "Add client")}
          onAddAnyway={editor.handleAddAnyway}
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
 * The setup wizard's Add download client dialog: a new client's pane in a
 * dialog, under the wizard's guard id so it never claims the settings page's.
 */
export function DownloadClientEditor({
  open,
  onOpenChange,
  guardId,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  guardId: GuardId;
}) {
  const editor = useDownloadClientEditor({
    guardId,
    idle: { seed: undefined },
    onClosed: () => onOpenChange(false),
  });
  return (
    <ConnectionEditorDialog
      open={open}
      editor={editor}
      title="Add download client"
      description="A download client cider sends what it grabs to."
    >
      <DownloadClientPane editor={editor} />
    </ConnectionEditorDialog>
  );
}
