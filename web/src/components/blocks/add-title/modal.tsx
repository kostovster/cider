import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";

import { api, errorMessage, isLibraryOff } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useCatalogSearch } from "@/components/blocks/add-title/catalog";
import {
  albumOf,
  candidateTitle,
  heldArtistOf,
  KIND_COPY,
} from "@/components/blocks/add-title/pick";
import { ConfigureStep, HeldArtistStep } from "@/components/blocks/add-title/questions-step";
import { SearchStep } from "@/components/blocks/add-title/search-step";
import { LibraryOff } from "@/components/blocks/library-off";
import { ErrorState } from "@/components/primitives/error-state";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import type { AddPick, AddTitleModalState } from "@/store/add-title";

export interface AddTitleModalProps {
  /** A pick opens the Add dialog with no search step to go back to. */
  opening: AddTitleModalState;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function AddTitleModal({ opening, open, onOpenChange }: AddTitleModalProps) {
  const kind = opening.step === "add" ? opening.pick.kind : opening.kind;
  const initialQuery = opening.step === "search" ? opening.query : "";
  const initialPick = opening.step === "add" ? opening.pick : null;
  const copy = KIND_COPY[kind];
  const layout = useLayout();
  const [draft, setDraft] = useState(initialQuery);
  const [query, setQuery] = useState(initialQuery);
  const [selected, setSelected] = useState<AddPick | null>(initialPick);

  // Reset the flow to its seeded state every time the modal opens, so a second
  // open (a different deep-link, a different kind) never shows stale results.
  useEffect(() => {
    if (open) {
      setDraft(initialQuery);
      setQuery(initialQuery);
      setSelected(initialPick);
    }
  }, [open, initialQuery, initialPick]);

  const rootFolders = useQuery({ ...queries.rootFolders(), enabled: open });
  const profiles = useQuery({ ...queries.qualityProfiles(), enabled: open });
  const metadataProfiles = useQuery({
    ...queries.metadataProfiles(),
    enabled: open && kind === "artist",
  });

  const searching = open && selected === null && initialPick === null;
  const catalog = useCatalogSearch(kind, query, searching);

  const mediaType = TITLE_LIBRARY[kind];
  const kindRootFolders = (rootFolders.data ?? []).filter(
    (folder) => folder.media_type === mediaType,
  );
  const kindProfiles = (profiles.data ?? []).filter((profile) => profile.media_type === mediaType);

  const handleSubmit = (event: React.SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSelected(null);
    setQuery(draft.trim());
  };

  // An album pick whose artist the library holds adds just the album, so it
  // waits for the library's artists before it shows either way.
  const albumPick = selected === null ? null : albumOf(selected);
  const libraryArtists = useQuery({
    queryKey: queryKeys.artists({}),
    queryFn: ({ signal }) => api.listArtists({}, signal),
    enabled: open && albumPick !== null,
  });
  const heldArtist = heldArtistOf(albumPick, libraryArtists.data);

  // The Add dialog waits for the lists it defaults from, so its selects never
  // seed on an empty list.
  const listsReady =
    rootFolders.isSuccess &&
    profiles.isSuccess &&
    (kind !== "artist" || metadataProfiles.isSuccess);
  const listsError = rootFolders.error ?? profiles.error ?? metadataProfiles.error;
  const onBack = initialPick === null ? () => setSelected(null) : null;
  const pickBody = (pick: AddPick) => {
    const title = candidateTitle(pick.candidate);
    if (albumPick !== null && libraryArtists.error) {
      return (
        <PickError
          title={title}
          message={errorMessage(libraryArtists.error, "Couldn't read the library's artists.")}
          onRetry={() => {
            // refetch never rejects; a failure renders this error state again.
            void libraryArtists.refetch();
          }}
        />
      );
    }
    if (albumPick !== null && !libraryArtists.isSuccess) {
      return <PickLoading title={title} />;
    }
    if (albumPick !== null && heldArtist !== null) {
      return (
        <HeldArtistStep
          layout={layout}
          pick={pick}
          album={albumPick}
          artist={heldArtist}
          onBack={onBack}
          onCancel={() => onOpenChange(false)}
          onAdded={() => onOpenChange(false)}
        />
      );
    }
    if (listsError) {
      return (
        <PickError
          title={title}
          message={errorMessage(listsError, "Couldn't load the settings.")}
          onRetry={() => {
            // refetch never rejects; a failure renders this error state again.
            void rootFolders.refetch();
            void profiles.refetch();
            void metadataProfiles.refetch();
          }}
        />
      );
    }
    if (!listsReady) {
      return <PickLoading title={title} />;
    }
    return (
      <ConfigureStep
        layout={layout}
        pick={pick}
        rootFolders={kindRootFolders}
        profiles={kindProfiles}
        metadataProfiles={metadataProfiles.data ?? []}
        onBack={onBack}
        onCancel={() => onOpenChange(false)}
        onAdded={() => onOpenChange(false)}
      />
    );
  };
  const body = selected ? (
    pickBody(selected)
  ) : (
    <>
      <DialogHeader
        chrome={false}
        className="flex-row items-center gap-2.5 border-b border-border px-4.5 py-4 text-left"
      >
        <span className="text-link" aria-hidden>
          <Plus className="size-4.5" strokeWidth={2.25} />
        </span>
        <DialogTitle className="text-[15px]">{copy.title}</DialogTitle>
        <DialogDescription className="sr-only">{copy.promptDescription}</DialogDescription>
      </DialogHeader>
      <SearchStep
        copy={copy}
        draft={draft}
        onDraftChange={setDraft}
        onSubmit={handleSubmit}
        off={
          isLibraryOff(catalog.error) ? (
            <LibraryOff media={mediaType} onLeave={() => onOpenChange(false)} />
          ) : null
        }
        hasQuery={query.length > 0}
        loading={catalog.loading}
        error={catalog.error}
        partialError={catalog.partialError}
        picks={catalog.picks}
        onRetry={catalog.retry}
        onSelect={setSelected}
      />
    </>
  );

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        className={cn(
          "gap-0 p-0",
          layout === "desktop"
            ? "top-30 left-content-center max-w-130 translate-y-0 sm:max-w-130"
            : "top-auto bottom-0 left-0 max-h-[92dvh] max-w-none translate-x-0 translate-y-0 overflow-y-auto rounded-none rounded-t-2xl border-x-0 border-b-0 pr-(--inset-right) pl-(--inset-left) data-[state=closed]:zoom-out-100 data-[state=open]:zoom-in-100 sm:max-w-none",
        )}
      >
        {layout === "phone" ? (
          <div aria-hidden className="mx-auto mt-2 h-1 w-9 shrink-0 rounded-full bg-input" />
        ) : null}
        {body}
      </DialogContent>
    </Dialog>
  );
}

function PickError({
  title,
  message,
  onRetry,
}: {
  title: string;
  message: string;
  onRetry: () => void;
}) {
  return (
    <div className="p-6">
      <DialogTitle className="sr-only">{title}</DialogTitle>
      <ErrorState message={message} onRetry={onRetry} />
    </div>
  );
}

function PickLoading({ title }: { title: string }) {
  return (
    <div className="flex flex-col gap-4 p-6" aria-busy>
      <DialogTitle className="sr-only">{title}</DialogTitle>
      <Skeleton className="h-21 w-full rounded-md" />
      <Skeleton className="h-9 w-full rounded-md" />
      <Skeleton className="h-9 w-full rounded-md" />
    </div>
  );
}
