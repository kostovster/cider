import { Fragment, type ReactNode } from "react";
import { Navigate } from "react-router";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { Controller } from "react-hook-form";
import { z } from "zod";
import { Folder, Trash2 } from "lucide-react";

import { api } from "@/lib/api";
import type { BrowseSettingsView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useSettingsForm } from "@/hooks/useSettingsForm";
import { PageHeader } from "@/components/primitives/page-header";
import { RowError } from "@/components/primitives/row-error";
import { EditPaneRow } from "@/components/blocks/edit-pane";
import { useEditPane } from "@/components/blocks/edit-pane-state";
import { SaveBar } from "@/components/blocks/save-bar";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { settingsHref, settingsSection } from "@/routes/admin/settings/sections";

const LIBRARY_PATH = settingsSection("library").path;
const BROWSE_ROOTS_PAGE = `${LIBRARY_PATH}/browse-roots`;

const schema = z.object({
  roots: z.array(z.string()).superRefine((roots, ctx) => {
    roots.forEach((root, index) => {
      const trimmed = root.trim();
      if (trimmed === "") {
        ctx.addIssue({ code: "custom", message: "Path is required", path: [index] });
      } else if (!trimmed.startsWith("/")) {
        ctx.addIssue({
          code: "custom",
          message: "Path must be absolute (start with /)",
          path: [index],
        });
      } else if (trimmed.split("/").includes("..")) {
        ctx.addIssue({ code: "custom", message: "Path must not contain ..", path: [index] });
      }
    });
  }),
});

function toValues(settings: BrowseSettingsView): z.input<typeof schema> {
  return { roots: settings.roots };
}

function useBrowseSettings() {
  return useQuery({
    queryKey: queryKeys.browseSettings(),
    queryFn: ({ signal }) => api.getBrowseSettings(signal),
  });
}

function useBrowseRootsForm(
  query: UseQueryResult<BrowseSettingsView>,
  afterSave: () => void = () => undefined,
) {
  return useSettingsForm({
    guardId: "library.browse-roots",
    guardLabel: "Browse roots",
    schema,
    query,
    toValues,
    fetchFresh: () => api.getBrowseSettings(),
    // The server replaces the whole list and the row holds nothing else, so the fresh row adds nothing.
    save: (values) => api.updateBrowseSettings({ roots: values.roots.map((root) => root.trim()) }),
    invalidate: [queryKeys.browseSettings(), queryKeys.browse("")],
    onSaved: afterSave,
  });
}

function BrowseRootsForm({
  query,
  rootsForm,
}: {
  query: UseQueryResult<BrowseSettingsView>;
  rootsForm: ReturnType<typeof useBrowseRootsForm>;
}) {
  const { form } = rootsForm;
  const rootErrors = form.formState.errors.roots;

  if (query.error) {
    return <RowError error={query.error} fallback="Couldn't load the browse roots." />;
  }
  if (!rootsForm.isReady) {
    return <Skeleton aria-hidden className="h-24 w-full rounded-lg" />;
  }
  return (
    // Fire-and-forget is safe: submit catches every failure and shows it in the save bar.
    <form onSubmit={(event) => void rootsForm.submit(event)} className="flex flex-col gap-4">
      <Controller
        control={form.control}
        name="roots"
        render={({ field }) => (
          <div className="flex flex-col gap-3">
            {field.value.length === 0 ? (
              <p className="text-small text-muted-foreground">
                No browse roots. Add one to narrow the folder picker.
              </p>
            ) : (
              field.value.map((root, index) => (
                <div key={index} className="flex flex-col gap-1">
                  <div className="flex items-center gap-2">
                    <Input
                      value={root}
                      onChange={(event) =>
                        field.onChange(
                          field.value.map((current, i) =>
                            i === index ? event.target.value : current,
                          ),
                        )
                      }
                      placeholder="/mnt/media"
                      className="font-mono max-lg:h-11"
                      aria-label={`Browse root ${index + 1}`}
                    />
                    <Button
                      type="button"
                      variant="outline"
                      size="icon"
                      className="max-lg:size-11"
                      onClick={() => field.onChange(field.value.filter((_, i) => i !== index))}
                      aria-label={`Remove browse root ${index + 1}`}
                    >
                      <Trash2 aria-hidden />
                    </Button>
                  </div>
                  {rootErrors?.[index] ? (
                    <p className="text-small text-status-failed">{rootErrors[index]?.message}</p>
                  ) : null}
                </div>
              ))
            )}
            <div>
              <Button
                type="button"
                variant="outline"
                className="max-lg:h-11"
                onClick={() => field.onChange([...field.value, ""])}
              >
                Add root
              </Button>
            </div>
          </div>
        )}
      />
      <SaveBar
        isDirty={rootsForm.isDirty}
        isSaving={rootsForm.isSaving}
        error={rootsForm.saveError}
        onDiscard={rootsForm.discard}
      />
    </form>
  );
}

function summary(roots: readonly string[] | undefined): ReactNode {
  if (roots === undefined) {
    return "Folders the folder picker may open";
  }
  if (roots.length === 0) {
    return "Folder picker opens the folders cider sees";
  }
  return (
    <>
      Folder picker opens{" "}
      {roots.map((root, index) => (
        <Fragment key={root}>
          {index === 0 ? null : ", "}
          <span className="font-mono">{root}</span>
        </Fragment>
      ))}
    </>
  );
}

function phoneSummary(roots: readonly string[] | undefined): string {
  if (roots === undefined) {
    return "Folders the picker may open";
  }
  return roots.length === 0
    ? "All folders cider sees"
    : formatCountOf(roots.length, { one: "folder", many: "folders" });
}

/**
 * Settings › Library's Advanced group, the browse roots' row: from `lg` Edit opens
 * them in place (and a `#browse-roots` link does), below it the row pushes their page.
 */
export function BrowseRootsCard() {
  const layout = useLayout();
  const query = useBrowseSettings();

  return (
    <SettingsGroup anchor="browse-roots" title="Advanced" drawn>
      <div className={SETTINGS_CARD}>
        {layout === "phone" ? (
          <SettingsRow
            leading={<RowTile icon={Folder} />}
            title="Browse roots"
            detail={phoneSummary(query.data?.roots)}
            to={BROWSE_ROOTS_PAGE}
          />
        ) : (
          <BrowseRootsRow query={query} />
        )}
      </div>
    </SettingsGroup>
  );
}

function BrowseRootsRow({ query }: { query: UseQueryResult<BrowseSettingsView> }) {
  const pane = useEditPane("browse-roots");
  const rootsForm = useBrowseRootsForm(query, pane.close);
  return (
    <EditPaneRow
      icon={Folder}
      title="Browse roots"
      facts={summary(query.data?.roots)}
      pane={pane}
      isDirty={rootsForm.isDirty}
      onDiscard={rootsForm.discard}
    >
      <BrowseRootsForm query={query} rootsForm={rootsForm} />
    </EditPaneRow>
  );
}

/** The phone's Browse roots page, pushed from Settings › Library; from `lg` the row opens on Library. */
export function BrowseRootsPage() {
  const layout = useLayout();
  const query = useBrowseSettings();
  const rootsForm = useBrowseRootsForm(query);
  if (layout === "desktop") {
    return <Navigate to={settingsHref("library", "browse-roots")} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader
        title="Browse roots"
        back={{ label: "Library", to: LIBRARY_PATH }}
        description="The folders the folder picker may open when you choose a root folder or a download path."
      />
      <div className={cn(SETTINGS_CARD, "p-4")}>
        <BrowseRootsForm query={query} rootsForm={rootsForm} />
      </div>
    </div>
  );
}
