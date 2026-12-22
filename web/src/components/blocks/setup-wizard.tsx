/**
 * The first-run guide: five steps from an empty install to a working library,
 * shown on Home until the operator finishes or skips it.
 */
import { useState, type ReactNode } from "react";
import { toast } from "sonner";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check } from "lucide-react";

import { api, type LibraryMediaView, type SetupStatusView } from "@/lib/api";
import { LIBRARY_MEDIA, MEDIA } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { clientChip, factChip, rootStateChip, skippedFolders } from "@/lib/status";
import { cn } from "@/lib/utils";
import { useScanStatus, useStartScan } from "@/hooks/useLibraryScan";
import { DownloadClientEditor } from "@/components/blocks/download-client-editor";
import { IndexerEditor } from "@/components/blocks/indexer-editor";
import {
  RestartBanner,
  RestartLock,
  RestartWaitProvider,
} from "@/components/blocks/restart-banner";
import { StartScanButton } from "@/components/blocks/scan-panel";
import { RowTile, SETTINGS_CARD } from "@/components/blocks/settings-row";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { PageHeader } from "@/components/primitives/page-header";
import { StatusChip } from "@/components/primitives/status-chip";
import { useUnsavedChanges, type GuardId } from "@/components/primitives/unsaved-changes";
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
import { JellyfinCard } from "@/routes/admin/settings/JellyfinCard";
import { MetadataCard } from "@/routes/admin/settings/MetadataCard";
import { PlexCard } from "@/routes/admin/settings/PlexCard";
import { SCAN_CAPTION, ScanBody } from "@/routes/admin/settings/ScanCard";

const CLIENT_POLL_MS = 3_000;
const DONE = factChip("available", "Done");
const ADDED = factChip("available", "Added");

/**
 * The first-run guide in place of `children` until it is finished or skipped; `phoneActions`
 * stand in its header below `lg`. A reader the setup status refuses gets `children`.
 */
export function SetupWizardGate({
  children,
  phoneActions,
}: {
  children: ReactNode;
  phoneActions?: ReactNode;
}) {
  const { data: status } = useQuery({
    ...queries.setupStatus(),
    // A client added a moment ago counts once cider has read it.
    refetchInterval: ({ state }) =>
      state.data?.completed_at === null && !state.data.has_download_client ? CLIENT_POLL_MS : false,
  });

  // A failed re-read keeps the guide, and the dialog open in it: saving a key restarts cider.
  if (status === undefined || status.completed_at != null) {
    return <>{children}</>;
  }
  return <SetupWizard status={status} phoneActions={phoneActions} />;
}

type WizardDialog = "metadata" | "servers" | "folder" | "client" | "indexer";

interface WizardStep {
  readonly title: string;
  readonly text: string;
  readonly done: boolean;
  /** Whether cider is at it, so the operator's next step is a later one. */
  readonly working?: boolean;
  readonly body: (primary: boolean) => ReactNode;
}

function SetupWizard({
  status,
  phoneActions,
}: {
  status: SetupStatusView;
  phoneActions: ReactNode;
}) {
  const queryClient = useQueryClient();
  const [dialog, setDialog] = useState<WizardDialog | null>(null);
  const [media, setMedia] = useState<LibraryMediaView>("movies");
  const dialogProps = (name: WizardDialog) => ({
    open: dialog === name,
    onOpenChange: (open: boolean) => setDialog(open ? name : null),
  });
  const { data: scan } = useScanStatus();

  const complete = useMutation({
    mutationFn: () => api.completeSetup(),
    onSuccess: (next) => queryClient.setQueryData(queryKeys.setupStatus(), next),
    onError: () =>
      toast.error("Couldn't save setup progress. Check your connection and try again."),
  });

  const hasMetadata = status.has_tmdb_key || status.has_musicbrainz_contact;
  const steps: WizardStep[] = [
    {
      title: "Titles and artwork",
      text: "Movies and series need a free TMDB key, music a contact email.",
      done: hasMetadata,
      body: (primary) => (
        <StepButton primary={primary} onClick={() => setDialog("metadata")}>
          Add key and email
        </StepButton>
      ),
    },
    {
      title: "Your folders",
      text: "Where your movies, series and music are, or will go.",
      done: status.has_root_folder,
      body: (primary) => (
        <FolderRows
          primary={primary}
          onAdd={(next) => {
            setMedia(next);
            setDialog("folder");
          }}
        />
      ),
    },
    {
      title: "What you already have",
      text: SCAN_CAPTION,
      done: scan?.state === "completed" && skippedFolders(scan) === null,
      working: scan?.state === "running",
      body: (primary) => (
        <ScanStep
          primary={primary}
          hasFolder={status.has_root_folder}
          onMissingSetting={() => setDialog("metadata")}
        />
      ),
    },
    {
      title: "Download client",
      text: "qBittorrent, SABnzbd, NZBGet or slskd fetches what cider finds.",
      done: status.has_download_client,
      body: (primary) => (
        <>
          {status.has_download_client ? null : <SilentClients />}
          <StepButton primary={primary} onClick={() => setDialog("client")}>
            Add download client
          </StepButton>
        </>
      ),
    },
    {
      title: "Sources",
      text: "Where cider searches.",
      done: status.has_indexer,
      body: (primary) => (
        <StepButton primary={primary} onClick={() => setDialog("indexer")}>
          Add indexer
        </StepButton>
      ),
    },
  ];
  // The scan is the one step a library can work without.
  const canFinish =
    hasMetadata && status.has_root_folder && status.has_download_client && status.has_indexer;
  const next = canFinish ? -1 : steps.findIndex((step) => !step.done && !step.working);

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-6">
      <PageHeader
        title="Welcome to cider"
        tab="Setup"
        description="Five steps to a working library."
        phoneActions={phoneActions}
      />
      <ol className="flex flex-col gap-4">
        {steps.map((step, index) => (
          <StepCard key={step.title} number={index + 1} step={step} isNext={index === next} />
        ))}
      </ol>
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <h2 className="text-body font-medium">Plex or Jellyfin</h2>
          <p className="text-small text-muted-foreground">
            Optional. cider refreshes it after each import.
          </p>
        </div>
        <Button
          variant="outline"
          className="shrink-0 max-lg:h-11"
          onClick={() => setDialog("servers")}
        >
          Connect
        </Button>
      </div>
      <Button
        variant={canFinish ? "default" : "outline"}
        className="max-lg:h-11 max-lg:w-full lg:self-end"
        onClick={() => complete.mutate()}
        disabled={complete.isPending}
      >
        {canFinish ? "Finish setup" : "Skip for now"}
      </Button>

      <AddRootFolderDialog {...dialogProps("folder")} media={media} guardId="wizard.root-folders" />
      <DownloadClientEditor {...dialogProps("client")} guardId="wizard.download-clients" />
      <IndexerEditor {...dialogProps("indexer")} guardId="wizard.indexers" />
      <MetadataDialog {...dialogProps("metadata")} />
      <ServersDialog {...dialogProps("servers")} />
    </div>
  );
}

function StepButton({
  primary,
  onClick,
  children,
}: {
  primary: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <Button
      variant={primary ? "default" : "outline"}
      className="self-start max-lg:h-11"
      onClick={onClick}
    >
      {children}
    </Button>
  );
}

// Where a row wraps, its end stands under its words.
const UNDER_TILE = "@max-[16rem]:ml-[calc(32px+0.75rem)]";

function FolderRows({
  primary,
  onAdd,
}: {
  primary: boolean;
  onAdd: (media: LibraryMediaView) => void;
}) {
  const folders = useQuery(queries.rootFolders()).data ?? [];
  return (
    <div className={cn("@container", SETTINGS_CARD)}>
      {LIBRARY_MEDIA.map((media, index) => {
        const { label, icon } = MEDIA[media];
        const added = folders.filter((folder) => folder.media_type === media);
        const broken = added.map((folder) => rootStateChip(folder.state)).find((chip) => chip);
        return (
          <div
            key={media}
            className="flex min-h-14 items-center gap-3 px-4 py-2.5 @max-[16rem]:flex-wrap"
          >
            <RowTile icon={icon} />
            <div className="min-w-0 flex-1 @max-[16rem]:basis-[calc(100%-32px-0.75rem)]">
              <h3 className="text-body font-medium">{label}</h3>
              {added.map((folder) => (
                <p
                  key={folder.id}
                  className="font-mono text-small wrap-anywhere text-muted-foreground"
                >
                  {folder.path}
                </p>
              ))}
            </div>
            {added.length > 0 ? (
              <StatusChip status={broken ?? ADDED} className={cn("shrink-0", UNDER_TILE)} />
            ) : (
              <Button
                variant={primary && index === 0 ? "default" : "outline"}
                className={cn("shrink-0 max-lg:h-11", UNDER_TILE)}
                aria-label={`Add ${label} folder`}
                onClick={() => onAdd(media)}
              >
                Add folder
              </Button>
            )}
          </div>
        );
      })}
    </div>
  );
}

function ScanStep({
  primary,
  hasFolder,
  onMissingSetting,
}: {
  primary: boolean;
  hasFolder: boolean;
  onMissingSetting: () => void;
}) {
  const { data: view } = useScanStatus();
  const scan = useStartScan();
  return (
    <ScanBody
      scan={scan}
      reviewVariant="outline"
      onMissingSetting={onMissingSetting}
      startButton={
        <StartScanButton
          view={view}
          variant={primary ? "default" : "outline"}
          className="self-start max-lg:h-11"
          onStart={() => scan.start.mutate()}
          pending={scan.start.isPending}
          disabled={!hasFolder}
        />
      }
    />
  );
}

// A client that is added and does not count yet says why.
function SilentClients() {
  const clients = useQuery(queries.downloadClients()).data ?? [];
  return clients
    .filter((client) => client.enabled)
    .map((client) => (
      <p key={client.id} className="flex flex-wrap items-center gap-x-2 text-body">
        <span className="min-w-0 font-medium wrap-anywhere">{client.name}</span>
        <StatusChip status={clientChip(client)} variant="line" className="shrink-0 text-small" />
      </p>
    ));
}

interface WizardDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

// A save in flight, its restart wait included, holds the dialog open: a discard would not stop it.
function SettingsDialog({
  open,
  onOpenChange,
  title,
  description,
  guards,
  saving,
  children,
}: WizardDialogProps & {
  title: string;
  description: string;
  guards: readonly GuardId[];
  saving: boolean;
  children: ReactNode;
}) {
  const { isDirty } = useUnsavedChanges();
  const guard = useGuardedClose({
    isDirty: guards.some((id) => isDirty(id)),
    onClose: () => onOpenChange(false),
  });
  return (
    <>
      <Dialog
        open={open}
        onOpenChange={(next) => {
          if (!saving) {
            guard.onOpenChange(next);
          }
        }}
      >
        <DialogContent scrollBody className="sm:max-w-2xl" {...(saving ? {} : guard.contentProps)}>
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription className="sr-only">{description}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-6">
            <RestartWaitProvider>
              <RestartBanner />
              <RestartLock className="flex flex-col gap-6">{children}</RestartLock>
            </RestartWaitProvider>
          </DialogBody>
        </DialogContent>
      </Dialog>
      {guard.discardDialog}
    </>
  );
}

function MetadataDialog({ open, onOpenChange }: WizardDialogProps) {
  const [saving, setSaving] = useState(false);
  return (
    <SettingsDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Titles and artwork"
      description="The TMDB key and the MusicBrainz contact email."
      guards={["wizard.metadata"]}
      saving={saving}
    >
      <MetadataCard
        startOpen
        guardId="wizard.metadata"
        onSaved={() => onOpenChange(false)}
        onSavingChange={setSaving}
      />
    </SettingsDialog>
  );
}

function ServersDialog({ open, onOpenChange }: WizardDialogProps) {
  const [plexSaving, setPlexSaving] = useState(false);
  const [jellyfinSaving, setJellyfinSaving] = useState(false);
  return (
    <SettingsDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Plex or Jellyfin"
      description="The media server cider refreshes after each import."
      guards={["wizard.plex-server", "wizard.jellyfin-server"]}
      saving={plexSaving || jellyfinSaving}
    >
      <PlexCard guardId="wizard.plex-server" onSavingChange={setPlexSaving} />
      <JellyfinCard guardId="wizard.jellyfin-server" onSavingChange={setJellyfinSaving} />
    </SettingsDialog>
  );
}

function StepCard({ number, step, isNext }: { number: number; step: WizardStep; isNext: boolean }) {
  return (
    <li className="@container">
      <Card
        className="gap-2 px-4 py-5 lg:gap-1 lg:px-6"
        {...(isNext ? { "aria-current": "step" } : {})}
      >
        <div className="flex items-center gap-x-3 gap-y-1 @max-[16rem]:flex-wrap">
          <StepBadge number={number} done={step.done} />
          <h2 className="min-w-0 flex-1 text-body-m font-semibold lg:text-body @max-[16rem]:basis-[calc(100%-2.5rem)]">
            {step.title}
          </h2>
          {step.done ? <StatusChip status={DONE} className="shrink-0 @max-[16rem]:ml-10" /> : null}
        </div>
        <div className="flex flex-col gap-3 lg:pl-10">
          <p className="text-body text-muted-foreground">{step.text}</p>
          {step.body(isNext)}
        </div>
      </Card>
    </li>
  );
}

function StepBadge({ number, done }: { number: number; done: boolean }) {
  return (
    <span
      aria-hidden
      className={cn(
        "flex size-7 shrink-0 items-center justify-center rounded-full font-mono text-sm font-semibold",
        done ? "bg-status-available/15 text-status-available" : "bg-primary/15 text-foreground",
      )}
    >
      {done ? <Check className="size-4" /> : number}
    </span>
  );
}
