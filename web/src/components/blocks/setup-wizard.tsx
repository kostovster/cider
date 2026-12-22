/**
 * The first-run flow that walks a freshly
 * bootstrapped admin from an empty install to a working library: root folder →
 * download client → indexer → metadata providers → first title.
 *
 * `SetupWizardGate` shows the wizard only for an admin whose setup is
 * incomplete (`completed_at` null).
 */
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Check,
  Clapperboard,
  Film,
  FolderTree,
  Plug,
  Rss,
  ScanSearch,
  Tv,
  type LucideIcon,
} from "lucide-react";

import { api } from "@/lib/api";
import type { SetupStatusView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { skippedFolders } from "@/lib/status";
import { useUiStore } from "@/store";
import { cn } from "@/lib/utils";
import { PageHeader } from "@/components/primitives/page-header";
import { Section } from "@/components/primitives/section";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { useUnsavedChanges } from "@/components/primitives/unsaved-changes";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { AddRootFolderDialog } from "@/routes/admin/settings/groups/RootFoldersGroup";
import { ScanPanel } from "@/components/blocks/scan-panel";
import { DownloadClientEditor } from "@/components/blocks/download-client-editor";
import { IndexerEditor } from "@/components/blocks/indexer-editor";
import {
  RestartBanner,
  RestartLock,
  RestartWaitProvider,
} from "@/components/blocks/restart-banner";
import { MetadataCard } from "@/routes/admin/settings/MetadataCard";
import { PlexCard } from "@/routes/admin/settings/PlexCard";
import { JellyfinCard } from "@/routes/admin/settings/JellyfinCard";

export function SetupWizardGate({ children }: { children: React.ReactNode }) {
  const status = useQuery({
    queryKey: queryKeys.setupStatus(),
    queryFn: ({ signal }) => api.getSetupStatus(signal),
  });

  if (status.isPending || status.isError || status.data.completed_at != null) {
    return <>{children}</>;
  }

  return <SetupWizard status={status.data} />;
}

interface WizardStep {
  id: string;
  icon: LucideIcon;
  title: string;
  description: string;
  done: boolean;
  action: React.ReactNode;
}

function SetupWizard({ status }: { status: SetupStatusView }) {
  const queryClient = useQueryClient();
  const openAddModal = useUiStore((s) => s.openAddModal);
  const addTitleModal = useUiStore((s) => s.addTitleModal);
  const [rootOpen, setRootOpen] = useState(false);
  const [clientOpen, setClientOpen] = useState(false);
  const [indexerOpen, setIndexerOpen] = useState(false);
  const [connectOpen, setConnectOpen] = useState(false);
  const [metadataSaving, setMetadataSaving] = useState(false);
  const [plexSaving, setPlexSaving] = useState(false);
  const [jellyfinSaving, setJellyfinSaving] = useState(false);
  // A provider save in flight, its restart wait included, holds the dialog open: a discard would not stop it.
  const connectLocked = metadataSaving || plexSaving || jellyfinSaving;
  const { isDirty } = useUnsavedChanges();
  const connectGuard = useGuardedClose({
    isDirty:
      isDirty("wizard.metadata") ||
      isDirty("wizard.plex-server") ||
      isDirty("wizard.jellyfin-server"),
    onClose: () => setConnectOpen(false),
  });

  // invalidateQueries never rejects; a failed refetch shows in the status query's error state.
  const handleSaved = () =>
    void queryClient.invalidateQueries({ queryKey: queryKeys.setupStatus() });

  const complete = useMutation({
    mutationFn: () => api.completeSetup(),
    onSuccess: (next) => queryClient.setQueryData(queryKeys.setupStatus(), next),
    onError: () =>
      toast.error("Couldn't save setup progress — check your connection and try again."),
  });

  // The scan step's done-ness is not on the frozen SetupStatusView wire contract;
  // it is derived here from the scan-status query (shared with the embedded
  // ScanPanel), so a completed scan that passed no folder over marks the step done and lets
  // Finish emphasize.
  const { data: scan } = useQuery(queries.scanStatus());
  const scanCompleted = scan?.state === "completed" && skippedFolders(scan) === null;

  // The Add Title modal is owned by the admin shell, not this surface, so watch
  // the store slice: when it closes, re-read status so a title added through it
  // flips the final step without a manual refresh.
  const modalWasOpen = useRef(false);
  useEffect(() => {
    const open = addTitleModal !== null;
    if (modalWasOpen.current && !open) {
      // invalidateQueries never rejects; a failed refetch shows in that query's own error state.
      void queryClient.invalidateQueries({ queryKey: queryKeys.setupStatus() });
    }
    modalWasOpen.current = open;
  }, [addTitleModal, queryClient]);

  const steps: WizardStep[] = [
    {
      id: "root_folder",
      icon: FolderTree,
      title: "Add a root folder",
      description: "Tell cider where to store movies, series, and music on disk.",
      done: status.has_root_folder,
      action: (
        <Button
          variant={status.has_root_folder ? "outline" : "default"}
          onClick={() => setRootOpen(true)}
        >
          Add root folder
        </Button>
      ),
    },
    {
      id: "download_client",
      icon: Plug,
      title: "Connect a download client",
      description: "Add qBittorrent, SABnzbd, NZBGet or slskd so cider can fetch releases.",
      done: status.has_download_client,
      action: (
        <Button
          variant={status.has_download_client ? "outline" : "default"}
          onClick={() => setClientOpen(true)}
        >
          Add download client
        </Button>
      ),
    },
    {
      id: "indexer",
      icon: Rss,
      title: "Add an indexer",
      description: "Connect a tracker so cider can search for releases.",
      done: status.has_indexer,
      action: (
        <Button
          variant={status.has_indexer ? "outline" : "default"}
          onClick={() => setIndexerOpen(true)}
        >
          Add indexer
        </Button>
      ),
    },
    {
      id: "metadata_provider",
      icon: Clapperboard,
      title: "Connect metadata providers",
      description:
        "Add a TMDB key so search and browse return results, or a MusicBrainz contact email (under Advanced) for music. Plex or Jellyfin is optional. Connect Plex for watch-history cleanup and section mapping, or Jellyfin so it picks up each import.",
      done: status.has_metadata_provider,
      action: (
        <Button
          variant={status.has_metadata_provider ? "outline" : "default"}
          onClick={() => setConnectOpen(true)}
        >
          Connect providers
        </Button>
      ),
    },
    {
      id: "title",
      icon: Film,
      title: "Add your first title",
      description: "Search the catalog and start monitoring a movie or series.",
      done: status.has_titles,
      action: (
        <div className="flex flex-wrap gap-2">
          <Button
            variant={status.has_titles ? "outline" : "default"}
            onClick={() => openAddModal("movie")}
          >
            <Film className="size-4" aria-hidden />
            Add a movie
          </Button>
          <Button variant="outline" onClick={() => openAddModal("series")}>
            <Tv className="size-4" aria-hidden />
            Add a series
          </Button>
        </div>
      ),
    },
    {
      id: "scan",
      icon: ScanSearch,
      title: "Scan your library",
      description:
        "Already have movies, series, or music on disk? Scan your root folders and adopt what cider finds — no paths to type. Skippable; you can run it later from Settings.",
      done: scanCompleted,
      action: <ScanPanel startVariant={scanCompleted ? "outline" : "default"} />,
    },
  ];

  const allDone = steps.every((step) => step.done);

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-8">
      <PageHeader
        title="Welcome to cider"
        description="Six steps to a working library. cider handles the rest — monitor, grab, import, notify."
      />
      <Section title="Get started">
        <ol className="flex flex-col gap-4">
          {steps.map((step, index) => (
            <StepCard
              key={step.id}
              index={index + 1}
              icon={step.icon}
              title={step.title}
              description={step.description}
              done={step.done}
              dimmed={!step.done && index > 0 && !steps[index - 1]?.done}
            >
              {step.action}
            </StepCard>
          ))}
        </ol>
      </Section>
      <div className="flex items-center justify-end gap-3">
        <Button variant="ghost" onClick={() => complete.mutate()} disabled={complete.isPending}>
          Skip for now
        </Button>
        <Button
          variant={allDone ? "default" : "outline"}
          onClick={() => complete.mutate()}
          disabled={complete.isPending}
        >
          Finish setup
        </Button>
      </div>

      <AddRootFolderDialog
        open={rootOpen}
        onOpenChange={setRootOpen}
        onAdded={handleSaved}
        guardId="wizard.root-folders"
      />
      <DownloadClientEditor
        open={clientOpen}
        onOpenChange={setClientOpen}
        onSaved={handleSaved}
        guardId="wizard.download-clients"
      />
      <IndexerEditor
        open={indexerOpen}
        onOpenChange={setIndexerOpen}
        onSaved={handleSaved}
        guardId="wizard.indexers"
      />
      <Dialog
        open={connectOpen}
        onOpenChange={(open) => {
          if (!connectLocked) {
            connectGuard.onOpenChange(open);
          }
        }}
      >
        <DialogContent
          scrollBody
          className="sm:max-w-2xl"
          {...(connectLocked ? {} : connectGuard.contentProps)}
        >
          <DialogHeader>
            <DialogTitle>Connect providers</DialogTitle>
            <DialogDescription>
              Metadata keys unlock search and browse. Plex or Jellyfin is optional. Leave them blank
              to finish without them.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-6">
            <RestartWaitProvider>
              <RestartBanner />
              <RestartLock className="flex flex-col gap-6">
                <MetadataCard
                  onSaved={handleSaved}
                  onSavingChange={setMetadataSaving}
                  guardId="wizard.metadata"
                />
                <PlexCard
                  onSaved={handleSaved}
                  onSavingChange={setPlexSaving}
                  guardId="wizard.plex-server"
                />
                <JellyfinCard
                  onSaved={handleSaved}
                  onSavingChange={setJellyfinSaving}
                  guardId="wizard.jellyfin-server"
                />
              </RestartLock>
            </RestartWaitProvider>
          </DialogBody>
        </DialogContent>
      </Dialog>
      {connectGuard.discardDialog}
    </div>
  );
}

interface StepCardProps {
  index: number;
  icon: LucideIcon;
  title: string;
  description: string;
  done: boolean;
  dimmed?: boolean;
  children: React.ReactNode;
}

function StepCard({
  index,
  icon: Icon,
  title,
  description,
  done,
  dimmed = false,
  children,
}: StepCardProps) {
  return (
    <li className="list-none">
      <Card
        className={cn("gap-4 py-5", dimmed && "opacity-70")}
        aria-current={done ? undefined : "step"}
      >
        <div className="flex flex-col gap-4 px-6 sm:flex-row sm:items-start">
          <StepBadge index={index} done={done} />
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <div className="flex items-center gap-2">
              <Icon className="size-4 text-muted-foreground" aria-hidden />
              <span className="text-body font-semibold">{title}</span>
              {done ? (
                <span className="text-xs font-medium text-status-available">Done</span>
              ) : null}
            </div>
            <p className="text-body text-muted-foreground">{description}</p>
            <div className="mt-3">{children}</div>
          </div>
        </div>
      </Card>
    </li>
  );
}

function StepBadge({ index, done }: { index: number; done: boolean }) {
  return (
    <span
      className={cn(
        "flex size-7 shrink-0 items-center justify-center rounded-full font-mono text-sm font-semibold",
        done ? "bg-status-available/15 text-status-available" : "bg-primary/15 text-foreground",
      )}
    >
      {done ? (
        <Check className="size-4" aria-label="completed" />
      ) : (
        <span aria-hidden>{index}</span>
      )}
    </span>
  );
}
