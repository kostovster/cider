/**
 * MetadataProfileDialog. Creates a metadata profile, or edits
 * one: its name, its kind and the release types it monitors. The PATCH replaces
 * the whole profile. A seeded profile's kind is fixed (the server answers 409),
 * so its kind select is disabled and says why. On create, picking a kind resets
 * the release types to that kind's set. Registers the
 * `quality.metadata-profiles` guard, so Esc, overlay, close, Cancel and a route
 * change all ask before dropping edits.
 */
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { Check } from "lucide-react";

import { api } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { RELEASE_TYPES, releaseTypeLabel } from "@/lib/musicMeta";
import { cn } from "@/lib/utils";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { ProfileDialog } from "@/routes/admin/settings/quality/ProfileDialog";
import {
  METADATA_PROFILE_KINDS,
  buildMetadataProfileRequest,
  metadataProfileSchema,
  newMetadataProfileValues,
  parseMetadataProfileKind,
  releaseTypesForKind,
  toggleReleaseType,
  type MetadataProfileValues,
} from "@/routes/admin/settings/quality/metadata-profile-schema";

export interface MetadataProfileDialogProps {
  /** The profile to edit, as its form values; `null` creates one. */
  editing: { id: number; seeded: boolean; values: MetadataProfileValues } | null;
  onClose: () => void;
  onCloseAutoFocus?: (e: Event) => void;
  /** Adds Delete to the footer; it closes the editor, then runs. */
  onDelete?: () => void;
}

export function MetadataProfileDialog({
  editing,
  onClose,
  onCloseAutoFocus,
  onDelete,
}: MetadataProfileDialogProps) {
  const form = useForm<MetadataProfileValues>({
    resolver: zodResolver(metadataProfileSchema),
    defaultValues: editing?.values ?? newMetadataProfileValues(),
  });

  const kind = form.watch("kind");
  const allowed = form.watch("allowed_release_types");
  const idPrefix = editing === null ? "add-metadata-profile" : `metadata-profile-${editing.id}`;
  const kindLocked = editing?.seeded === true;

  const submit = (values: MetadataProfileValues) => {
    const body = buildMetadataProfileRequest(values);
    return editing === null
      ? api.createMetadataProfile(body)
      : api.updateMetadataProfile(editing.id, body);
  };

  const handleKindChange = (next: string) => {
    const parsed = parseMetadataProfileKind(next);
    if (parsed === null) {
      return;
    }
    form.setValue("kind", parsed, { shouldDirty: true });
    if (editing === null) {
      form.setValue("allowed_release_types", releaseTypesForKind(parsed), { shouldDirty: true });
    }
  };

  return (
    <ProfileDialog
      form={form}
      name="name"
      creating={editing === null}
      idPrefix={idPrefix}
      namePlaceholder="e.g. Albums only"
      title={editing === null ? "Add metadata profile" : `Edit ${editing.values.name}`}
      description="Which release types cider monitors for each artist on this profile."
      guard={{
        id: "quality.metadata-profiles",
        label:
          editing === null ? "New metadata profile" : `Metadata profile ${editing.values.name}`,
      }}
      noun="Metadata profile"
      listKey={queryKeys.metadataProfiles()}
      submit={submit}
      onClose={onClose}
      onCloseAutoFocus={onCloseAutoFocus}
      onDelete={onDelete}
    >
      <div className="flex flex-col gap-1.5">
        <Label htmlFor={`${idPrefix}-kind`}>Kind</Label>
        <Select value={kind} onValueChange={handleKindChange} disabled={kindLocked}>
          <SelectTrigger
            id={`${idPrefix}-kind`}
            aria-describedby={`${idPrefix}-kind-help`}
            className="w-full"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {METADATA_PROFILE_KINDS.map((option) => (
              <SelectItem key={option} value={option}>
                {option}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <p id={`${idPrefix}-kind-help`} className="text-[12px] text-muted-foreground">
          {kindLocked ? "A seeded profile keeps its kind. " : null}
          The release types below decide which albums are monitored.
        </p>
      </div>

      <fieldset>
        <legend className="mb-2 text-[13px] text-muted-foreground">Monitored release types</legend>
        <div className="flex flex-wrap gap-2">
          {RELEASE_TYPES.map((type) => {
            const selected = allowed.includes(type);
            return (
              <button
                key={type}
                type="button"
                aria-pressed={selected}
                onClick={() =>
                  form.setValue("allowed_release_types", toggleReleaseType(allowed, type), {
                    shouldDirty: true,
                  })
                }
                className={cn(
                  "inline-flex min-h-6 items-center gap-1 rounded-sm px-2.5 py-1 text-[12px] transition-colors max-sm:min-h-11",
                  "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                  selected
                    ? "bg-status-available-soft text-foreground"
                    : "bg-secondary text-muted-on-fill hover:text-foreground",
                )}
              >
                {selected ? <Check className="size-3 text-status-available" aria-hidden /> : null}
                {releaseTypeLabel(type)}
              </button>
            );
          })}
        </div>
        <p className="mt-2 text-[12px] text-muted-foreground">
          With none selected, cider tracks the artist but monitors no albums.
        </p>
      </fieldset>
    </ProfileDialog>
  );
}
