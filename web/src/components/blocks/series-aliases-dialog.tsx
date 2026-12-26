import { useId, useRef } from "react";
import { useFieldArray, useForm, type Control } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { z } from "zod";

import { api } from "@/lib/api";
import type { SeriesAliasInput, SeriesAliasView, SeriesDetailView, SeriesView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import { TextField } from "@/components/blocks/text-field";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Form } from "@/components/ui/form";

// The API's own cap on a series' release names.
const MAX_RELEASE_NAMES = 16;

const releaseNamesSchema = z.object({
  aliases: z
    .array(
      z.object({
        title: z.string().trim().min(1, "Enter the name"),
        // A first digit of 0 would reach the server as a shorter number, so it is refused here.
        year: z
          .string()
          .trim()
          .regex(/^([1-9]\d{3})?$/, "A four-digit year, or leave it empty"),
      }),
    )
    .max(MAX_RELEASE_NAMES),
});

type ReleaseNamesValues = z.infer<typeof releaseNamesSchema>;
type ReleaseNameValues = ReleaseNamesValues["aliases"][number];

function formRow(alias: SeriesAliasView): ReleaseNameValues {
  return { title: alias.title, year: alias.year === null ? "" : String(alias.year) };
}

function aliasInput({ title, year }: ReleaseNameValues): SeriesAliasInput {
  return year === "" ? { title } : { title, year: Number(year) };
}

/**
 * Edit a series' extra release names. Mount it only while open: it starts from
 * `series.aliases` each time it mounts.
 */
export function SeriesAliasesDialog({
  series,
  onClose,
}: {
  series: SeriesView;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const form = useForm<ReleaseNamesValues>({
    resolver: zodResolver(releaseNamesSchema),
    defaultValues: { aliases: series.aliases.map(formRow) },
  });
  const guard = useGuardedClose({ isDirty: form.formState.isDirty, onClose });

  const save = useMutation({
    mutationFn: (values: ReleaseNamesValues) =>
      api.setSeriesAliases(series.id, { aliases: values.aliases.map(aliasInput) }),
    onSuccess: (saved) => {
      // The answer carries no episode counts, so only its names go into the page's cache.
      queryClient.setQueryData<SeriesDetailView>(queryKeys.series(series.id), (detail) =>
        detail === undefined
          ? undefined
          : { ...detail, series: { ...detail.series, aliases: saved.aliases } },
      );
      void invalidateLibrary(queryClient, "tv");
      toast.success("Release names saved");
      onClose();
    },
  });

  return (
    <>
      <Dialog
        open
        onOpenChange={(open) => {
          if (!save.isPending) {
            guard.onOpenChange(open);
          }
        }}
      >
        <DialogContent scrollBody data-visual-scope {...(save.isPending ? {} : guard.contentProps)}>
          <DialogHeader>
            <DialogTitle>Release names</DialogTitle>
            <DialogDescription>
              Other names that releases of {series.title} go by. Searches and imports take them as
              this series.
            </DialogDescription>
          </DialogHeader>
          <Form {...form}>
            <form
              noValidate
              onSubmit={(event) => {
                // save.mutate shows its own failure in the dialog, so handleSubmit never rejects.
                void form.handleSubmit((values) => save.mutate(values))(event);
              }}
            >
              <DialogBody className="flex flex-col gap-4">
                <ReleaseNameRows control={form.control} />
                {save.isError ? (
                  <RowError error={save.error} fallback="The release names could not be saved." />
                ) : null}
              </DialogBody>
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  className="max-lg:h-11"
                  disabled={save.isPending}
                  onClick={guard.requestClose}
                >
                  Cancel
                </Button>
                <Button type="submit" className="max-lg:h-11" disabled={save.isPending}>
                  {save.isPending ? "Saving…" : "Save"}
                </Button>
              </DialogFooter>
            </form>
          </Form>
        </DialogContent>
      </Dialog>
      {guard.discardDialog}
    </>
  );
}

function ReleaseNameRows({ control }: { control: Control<ReleaseNamesValues> }) {
  const headingId = useId();
  const addButton = useRef<HTMLButtonElement>(null);
  const { fields, append, remove } = useFieldArray({ control, name: "aliases" });

  return (
    <div role="group" aria-labelledby={headingId} className="flex flex-col gap-2">
      <span id={headingId} className="sr-only">
        Release names
      </span>
      {fields.length === 0 ? (
        <p className="text-muted-foreground">No release names yet.</p>
      ) : (
        // Below sm a row takes two lines, the name on the first, so the column headings give way
        // to each field's own label, and the remove button drops by a label's height and gap to
        // sit beside the year's input.
        <div className="grid grid-cols-[6rem_minmax(0,1fr)_auto] items-start gap-2 sm:grid-cols-[minmax(0,1fr)_6rem_auto]">
          <span aria-hidden className="hidden text-small text-muted-foreground sm:block">
            Name
          </span>
          <span aria-hidden className="col-span-2 hidden text-small text-muted-foreground sm:block">
            Year
          </span>
          {fields.map((row, index) => (
            <div key={row.id} className="contents">
              <TextField
                control={control}
                name={`aliases.${index}.title`}
                label={`Release name ${index + 1}`}
                labelClassName="text-small text-muted-foreground sm:sr-only"
                itemClassName="col-span-3 sm:col-span-1"
                autoComplete="off"
              />
              <TextField
                control={control}
                name={`aliases.${index}.year`}
                label={`Year ${index + 1}`}
                labelClassName="text-small text-muted-foreground sm:sr-only"
                inputMode="numeric"
                autoComplete="off"
                placeholder="Any year"
              />
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="col-start-3 mt-[calc(var(--text-small--line-height)+--spacing(2))] size-11 sm:col-start-auto sm:mt-0 lg:size-9"
                aria-label={`Remove release name ${index + 1}`}
                onClick={() => {
                  // The clicked button unmounts with its row; keep focus inside the list.
                  addButton.current?.focus();
                  remove(index);
                }}
              >
                <Trash2 aria-hidden />
              </Button>
            </div>
          ))}
        </div>
      )}
      {fields.length < MAX_RELEASE_NAMES ? (
        <Button
          ref={addButton}
          type="button"
          variant="outline"
          className={cn("self-start", WRAPPING_ACTION)}
          onClick={() => append({ title: "", year: "" })}
        >
          <Plus aria-hidden />
          Add a name
        </Button>
      ) : (
        <p className="text-small text-muted-foreground">
          A series takes at most {MAX_RELEASE_NAMES} release names.
        </p>
      )}
    </div>
  );
}
