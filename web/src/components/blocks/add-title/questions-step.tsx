import { Link, useNavigate } from "react-router";
import { Controller, useForm, type Control } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { ArrowLeft, Plus, X } from "lucide-react";

import { errorMessage } from "@/lib/api";
import type {
  AlbumCandidateView,
  ArtistView,
  MetadataProfileView,
  QualityProfileView,
  RootFolderView,
} from "@/lib/api";
import { profileWantsLabel } from "@/lib/movieMeta";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import { useGetAlbum } from "@/hooks/useGetAlbum";
import type { Layout } from "@/hooks/useLayout";
import {
  albumOf,
  candidateMeta,
  candidateThumb,
  candidateTitle,
  isAlbumCandidate,
  KIND_COPY,
} from "@/components/blocks/add-title/pick";
import {
  configureSchema,
  SEASON_MONITORS,
  useAddTitle,
  type ConfigureValues,
} from "@/components/blocks/add-title/use-add-title";
import { Artwork } from "@/components/primitives/artwork";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import {
  DialogBody,
  DialogClose,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { settingsHref } from "@/routes/admin/settings/sections";
import type { AddPick, AddTitleKind } from "@/store/add-title";

// An album pick sends it unasked: the add gets the picked album whatever the profile allows, and
// the profile decides only what the artist releases later.
function defaultMetadataProfileId(metadataProfiles: readonly MetadataProfileView[]): string {
  const preferred = metadataProfiles.find((profile) => profile.is_default);
  return preferred ? String(preferred.id) : "";
}

function ConfigureHeader({
  pick,
  phone,
  onBack,
}: {
  pick: AddPick;
  phone: boolean;
  onBack: (() => void) | null;
}) {
  const thumb = candidateThumb(pick);
  return (
    <DialogHeader
      chrome={false}
      className={cn("flex-row items-start gap-4 text-left", phone ? "px-4 pt-4" : "px-6 pt-5")}
    >
      <Artwork
        thumb={thumb}
        size="w185"
        lazy
        className={cn(
          "shrink-0 overflow-hidden rounded-md bg-secondary",
          thumb.shape === "poster" ? "h-21 w-14" : "size-14",
          thumb.shape === "round" && "rounded-full",
        )}
        glyphClassName="size-[40%]"
      />
      <div className="min-w-0 flex-1">
        <DialogTitle className="text-section">{candidateTitle(pick.candidate)}</DialogTitle>
        <DialogDescription className={cn("mt-1", phone ? "text-small" : "text-body")}>
          {candidateMeta(pick)}
        </DialogDescription>
        {onBack ? (
          <button
            type="button"
            onClick={onBack}
            className="mt-1 -ml-1 inline-flex min-h-11 items-center gap-1.5 rounded-sm px-1 text-small text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring lg:min-h-0"
          >
            <ArrowLeft className="size-3.5" aria-hidden />
            Back to results
          </button>
        ) : null}
      </div>
      {phone ? null : (
        <DialogClose asChild>
          <Button variant="ghost" size="icon" aria-label="Close">
            <X className="size-4" />
          </Button>
        </DialogClose>
      )}
    </DialogHeader>
  );
}

const NOTICE =
  "rounded-md border border-status-failed/40 bg-status-failed/10 px-3 py-2 text-xs text-foreground";

function ConfigureNotices({
  pick,
  unaddable,
  hasRootFolder,
}: {
  pick: AddPick;
  unaddable: boolean;
  hasRootFolder: boolean;
}) {
  const album = albumOf(pick);
  return (
    <>
      {album !== null && !unaddable ? (
        <p className="text-small text-muted-foreground">
          This adds {album.artist_name ?? "the artist"} too, and gets only this album.
        </p>
      ) : null}

      {pick.kind === "series" && unaddable ? (
        <p className={NOTICE}>
          This result has no TMDB id, so it cannot be added. Try a different match.
        </p>
      ) : null}

      {album !== null && unaddable ? (
        <p className={NOTICE}>
          This release carries no artist credit, so it cannot be added. Try a different match.
        </p>
      ) : null}

      {hasRootFolder ? null : (
        <p className={NOTICE}>
          No root folder is configured for {KIND_COPY[pick.kind].rootFolderNoun}, so this cannot be
          added yet.{" "}
          <Link
            to={settingsHref("library", "root-folders")}
            className="font-medium text-foreground underline"
          >
            Add one in Settings → Library
          </Link>
          .
        </p>
      )}
    </>
  );
}

type SelectName = "rootFolderId" | "profileId" | "seasonMonitor" | "metadataProfileId";

function SelectField({
  control,
  name,
  id,
  label,
  hint,
  placeholder,
  triggerClassName,
  options,
}: {
  control: Control<ConfigureValues>;
  name: SelectName;
  id: string;
  label: string;
  hint?: string | undefined;
  placeholder?: string;
  triggerClassName: string;
  options: readonly { value: string; label: string }[];
}) {
  return (
    <Field id={id} label={label} hint={hint}>
      <Controller
        control={control}
        name={name}
        render={({ field }) => (
          <Select value={field.value} onValueChange={field.onChange}>
            <SelectTrigger id={id} className={triggerClassName}>
              <SelectValue placeholder={placeholder} />
            </SelectTrigger>
            <SelectContent>
              {options.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      />
    </Field>
  );
}

function SwitchField({
  control,
  name,
  id,
  label,
  phone,
}: {
  control: Control<ConfigureValues>;
  name: "monitored";
  id: string;
  label: string;
  phone: boolean;
}) {
  return (
    <Controller
      control={control}
      name={name}
      render={({ field }) => (
        <SwitchRow
          id={id}
          label={label}
          checked={field.value}
          onChange={field.onChange}
          phone={phone}
        />
      )}
    />
  );
}

function KindField({
  kind,
  control,
  triggerClassName,
  metadataProfiles,
}: {
  kind: Exclude<AddTitleKind, "movie">;
  control: Control<ConfigureValues>;
  triggerClassName: string;
  metadataProfiles: readonly MetadataProfileView[];
}) {
  return kind === "series" ? (
    <SelectField
      control={control}
      name="seasonMonitor"
      id="add-season-monitor"
      label="Monitor seasons"
      triggerClassName={triggerClassName}
      options={SEASON_MONITORS}
    />
  ) : (
    <SelectField
      control={control}
      name="metadataProfileId"
      id="add-metadata-profile"
      label="Metadata profile"
      placeholder="Select…"
      triggerClassName={triggerClassName}
      options={metadataProfiles.map((option) => ({
        value: String(option.id),
        label: option.name,
      }))}
    />
  );
}

export function ConfigureStep({
  layout,
  pick,
  rootFolders,
  profiles,
  metadataProfiles,
  onBack,
  onCancel,
  onAdded,
}: {
  layout: Layout;
  pick: AddPick;
  rootFolders: RootFolderView[];
  profiles: QualityProfileView[];
  metadataProfiles: MetadataProfileView[];
  // Back to the search results; `null` when the modal opened on this candidate.
  onBack: (() => void) | null;
  onCancel: () => void;
  onAdded: () => void;
}) {
  const { kind, candidate } = pick;
  const copy = KIND_COPY[kind];
  const pickedAlbum = isAlbumCandidate(candidate);
  const phone = layout === "phone";
  const form = useForm<ConfigureValues>({
    resolver: zodResolver(configureSchema(kind)),
    mode: "onChange",
    defaultValues: {
      rootFolderId: rootFolders[0] ? String(rootFolders[0].id) : "",
      profileId: profiles[0] ? String(profiles[0].id) : "",
      metadataProfileId: defaultMetadataProfileId(metadataProfiles),
      seasonMonitor: "LatestOnly",
      monitored: true,
    },
  });
  const { add, unaddable, pending, failure } = useAddTitle(pick, onAdded);
  const profileId = form.watch("profileId");
  const profile = profiles.find((p) => String(p.id) === profileId);

  return (
    <>
      <ConfigureHeader pick={pick} phone={phone} onBack={onBack} />

      <DialogBody
        className={cn("mx-0 my-0 flex flex-col gap-4", phone ? "px-4 py-4" : "px-6 py-4")}
      >
        <ConfigureNotices
          pick={pick}
          unaddable={unaddable}
          hasRootFolder={rootFolders.length > 0}
        />

        <SelectField
          control={form.control}
          name="rootFolderId"
          id="add-root-folder"
          label="Root folder"
          placeholder="Select…"
          triggerClassName="w-full font-mono"
          options={rootFolders.map((folder) => ({ value: String(folder.id), label: folder.path }))}
        />
        <SelectField
          control={form.control}
          name="profileId"
          id="add-quality-profile"
          label="Quality profile"
          hint={profile ? profileWantsLabel(profile) : undefined}
          placeholder="Select…"
          triggerClassName="w-full"
          options={profiles.map((option) => ({ value: String(option.id), label: option.name }))}
        />
        {kind !== "movie" && !pickedAlbum ? (
          <>
            <KindField
              kind={kind}
              control={form.control}
              triggerClassName="w-full"
              metadataProfiles={metadataProfiles}
            />
            <SwitchField
              control={form.control}
              name="monitored"
              id="add-monitored"
              label={copy.monitorLabel}
              phone={phone}
            />
          </>
        ) : null}

        <AddFailure failure={failure} title={candidateTitle(candidate)} />
      </DialogBody>

      <AddFooter phone={phone} onCancel={onCancel}>
        <AddButton
          phone={phone}
          label={pickedAlbum ? "Add album" : copy.title}
          pending={pending}
          disabled={!form.formState.isValid || unaddable}
          // handleSubmit catches nothing: add's mutations report their own failures.
          onClick={() => void form.handleSubmit(add)()}
        />
      </AddFooter>
    </>
  );
}

// An album of an artist the library holds adds just that album: there is no
// placement to choose, so no form either.
export function HeldArtistStep({
  layout,
  pick,
  album,
  artist,
  onBack,
  onCancel,
  onAdded,
}: {
  layout: Layout;
  pick: AddPick;
  album: AlbumCandidateView;
  artist: ArtistView;
  onBack: (() => void) | null;
  onCancel: () => void;
  onAdded: () => void;
}) {
  const phone = layout === "phone";
  const navigate = useNavigate();
  const getAlbum = useGetAlbum(artist.id);
  const handleAdd = () =>
    getAlbum.mutate(album.mb_id, {
      onSuccess: (added) => {
        onAdded();
        navigate(titlePath("album", added.id));
      },
    });
  return (
    <>
      <ConfigureHeader pick={pick} phone={phone} onBack={onBack} />

      <DialogBody
        className={cn("mx-0 my-0 flex flex-col gap-4", phone ? "px-4 py-4" : "px-6 py-4")}
      >
        <p className="text-small text-muted-foreground">
          {artist.name} is in your library; this adds the album to it.
        </p>
        <AddFailure failure={getAlbum.error} title={album.title} />
      </DialogBody>

      <AddFooter phone={phone} onCancel={onCancel}>
        <AddButton
          phone={phone}
          label="Add album"
          pending={getAlbum.isPending}
          disabled={false}
          onClick={handleAdd}
        />
      </AddFooter>
    </>
  );
}

function AddButton({
  phone,
  label,
  pending,
  disabled,
  onClick,
}: {
  phone: boolean;
  label: string;
  pending: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <Button
      onClick={onClick}
      disabled={disabled || pending}
      className={
        phone ? "h-11 w-full text-body-m" : cn(DESKTOP_ROW_ACTION, "border border-transparent")
      }
    >
      <Plus aria-hidden />
      {pending ? "Adding…" : label}
    </Button>
  );
}

function AddFailure({ failure, title }: { failure: unknown; title: string }) {
  return failure ? (
    <p
      role="alert"
      className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
    >
      {errorMessage(failure, `Couldn't add ${title}.`)}
    </p>
  ) : null;
}

function AddFooter({
  phone,
  onCancel,
  children,
}: {
  phone: boolean;
  onCancel: () => void;
  children: React.ReactNode;
}) {
  return phone ? (
    <div className="border-t border-border px-4 pt-2 pb-[max(1rem,var(--inset-bottom))]">
      {children}
    </div>
  ) : (
    <div className="flex justify-end gap-2 border-t border-border px-6 py-4">
      <Button variant="outline" className={DESKTOP_ROW_ACTION} onClick={onCancel}>
        Cancel
      </Button>
      {children}
    </div>
  );
}

function Field({
  id,
  label,
  hint,
  children,
}: {
  id: string;
  label: string;
  hint?: string | undefined;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint ? <span className="text-small text-muted-foreground">{hint}</span> : null}
    </div>
  );
}

function SwitchRow({
  id,
  label,
  checked,
  onChange,
  phone,
}: {
  id: string;
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  phone: boolean;
}) {
  return (
    <div className="flex min-h-11 items-center justify-between gap-4">
      <Label htmlFor={id} className={cn(phone && "text-body-m")}>
        {label}
      </Label>
      <span className="flex w-13 shrink-0 justify-center">
        <Switch id={id} size="drawn" checked={checked} onCheckedChange={onChange} />
      </span>
    </div>
  );
}
