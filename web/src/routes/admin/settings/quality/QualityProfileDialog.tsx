/**
 * QualityProfileDialog. Creates a quality profile, or edits one: its name, its
 * tiers, cutoff and upgrades, and for movies or TV the release language it admits.
 * The media type is chosen once, at create, and prefills the policy from that
 * type's seeded profile. Esc, overlay, close, Cancel and a route change all ask
 * before dropping edits.
 */
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";

import { api } from "@/lib/api";
import type { QualityProfileView } from "@/lib/api";
import { LIBRARY_MEDIA, MEDIA, libraryMediaOf } from "@/lib/libraryMedia";
import { PROFILE_LANGUAGES, profileLanguageLabel } from "@/lib/movieMeta";
import { queryKeys } from "@/lib/queryKeys";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { QualityPolicyFields } from "@/routes/admin/settings/QualityPolicyFields";
import { ProfileDialog } from "@/routes/admin/settings/quality/ProfileDialog";
import {
  MEDIA_LADDERS,
  policyDefaultsForMediaType,
  qualityProfileSchema,
  buildQualityProfileRequest,
  toggleTierInPolicy,
  type QualityProfileValues,
} from "@/routes/admin/settings/quality-profile-schema";

export interface QualityProfileDialogProps {
  /** The profile to edit, as its validated form values; `null` creates one. */
  editing: { id: number; values: QualityProfileValues } | null;
  /** The existing profiles, which prefill a new one's policy. */
  profiles: readonly QualityProfileView[];
  onClose: () => void;
  onCloseAutoFocus?: (e: Event) => void;
  /** Adds Delete to the footer; it closes the editor, then runs. */
  onDelete?: () => void;
}

export function QualityProfileDialog({
  editing,
  profiles,
  onClose,
  onCloseAutoFocus,
  onDelete,
}: QualityProfileDialogProps) {
  const form = useForm<QualityProfileValues>({
    resolver: zodResolver(qualityProfileSchema),
    defaultValues: editing?.values ?? {
      name: "",
      media_type: "movies",
      ...policyDefaultsForMediaType("movies", profiles),
    },
  });

  const mediaType = form.watch("media_type");
  const allowed = form.watch("allowed");
  const cutoff = form.watch("cutoff");
  const language = form.watch("language");
  const ladder = MEDIA_LADDERS[mediaType];
  const idPrefix = editing === null ? "add-profile" : `quality-profile-${editing.id}`;

  const submit = (values: QualityProfileValues) => {
    const body = buildQualityProfileRequest(values);
    return editing === null
      ? api.createQualityProfile(body)
      : api.updateQualityProfile(editing.id, body);
  };

  const handleMediaTypeChange = (next: string) => {
    const parsed = libraryMediaOf(next);
    if (parsed === null) {
      return;
    }
    const defaults = policyDefaultsForMediaType(parsed, profiles);
    form.setValue("media_type", parsed, { shouldDirty: true, shouldValidate: true });
    form.setValue("allowed", defaults.allowed, { shouldDirty: true, shouldValidate: true });
    form.setValue("cutoff", defaults.cutoff, { shouldDirty: true, shouldValidate: true });
    form.setValue("upgrade_allowed", defaults.upgrade_allowed, { shouldDirty: true });
    form.setValue("language", defaults.language, { shouldDirty: true });
  };

  const handleToggleTier = (tier: string) => {
    const next = toggleTierInPolicy(ladder, allowed, cutoff, tier);
    form.setValue("allowed", next.allowed, { shouldDirty: true, shouldValidate: true });
    form.setValue("cutoff", next.cutoff, { shouldDirty: true, shouldValidate: true });
  };

  return (
    <ProfileDialog
      form={form}
      name="name"
      creating={editing === null}
      idPrefix={idPrefix}
      namePlaceholder="e.g. 4K remux"
      title={editing === null ? "Add quality profile" : `Edit ${editing.values.name}`}
      description={
        editing === null
          ? "The library can't change later."
          : `${MEDIA[editing.values.media_type].label} profile`
      }
      guard={{
        id: "quality.quality-profiles",
        label: editing === null ? "New quality profile" : `Quality profile ${editing.values.name}`,
      }}
      noun="Quality profile"
      listKey={queryKeys.qualityProfiles()}
      submit={submit}
      className="sm:max-w-140"
      onClose={onClose}
      onCloseAutoFocus={onCloseAutoFocus}
      onDelete={onDelete}
    >
      {editing === null ? (
        <div className="flex flex-col gap-1.5">
          <Label htmlFor={`${idPrefix}-media-type`}>Library</Label>
          <Select value={mediaType} onValueChange={handleMediaTypeChange}>
            <SelectTrigger id={`${idPrefix}-media-type`} className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {LIBRARY_MEDIA.map((media) => (
                <SelectItem key={media} value={media}>
                  {MEDIA[media].label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ) : null}

      {/* Remounted per media type: a Radix Select handed a value its
          current options lack (the new ladder's cutoff) resets itself
          to "" through its hidden native select. */}
      <QualityPolicyFields
        key={mediaType}
        ladder={ladder}
        idPrefix={idPrefix}
        allowed={allowed}
        cutoff={cutoff}
        upgrade={
          mediaType === "music"
            ? null
            : {
                allowed: form.watch("upgrade_allowed"),
                onChange: (next) => form.setValue("upgrade_allowed", next, { shouldDirty: true }),
              }
        }
        allowedError={form.formState.errors.allowed?.message}
        cutoffError={form.formState.errors.cutoff?.message}
        onToggleTier={handleToggleTier}
        onCutoffChange={(tier) =>
          form.setValue("cutoff", tier, { shouldDirty: true, shouldValidate: true })
        }
      />

      {mediaType === "music" ? null : (
        <div className="flex flex-col gap-1.5">
          <Label htmlFor={`${idPrefix}-language`}>Language</Label>
          <Select
            value={language}
            onValueChange={(next) =>
              form.setValue("language", next, { shouldDirty: true, shouldValidate: true })
            }
          >
            <SelectTrigger
              id={`${idPrefix}-language`}
              aria-describedby={`${idPrefix}-language-help`}
              className="w-full"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {PROFILE_LANGUAGES.map((option) => (
                <SelectItem key={option} value={option}>
                  {profileLanguageLabel(option)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p id={`${idPrefix}-language-help`} className="text-small text-muted-foreground">
            Untagged and multi-language releases are kept.
          </p>
        </div>
      )}
    </ProfileDialog>
  );
}
