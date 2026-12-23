import { zodResolver } from "@hookform/resolvers/zod";

import { api } from "@/lib/api";
import type {
  CreateDownloadClientRequest,
  DownloadClientView,
  UpdateDownloadClientRequest,
} from "@/lib/api";
import type { DownloadClientKind } from "@/lib/connections";
import { applySecret } from "@/lib/secret";
import { queryKeys } from "@/lib/queryKeys";
import {
  DOWNLOAD_CLIENT_FORMS,
  downloadClientDefaults,
  downloadClientFormSchema,
  type DownloadClientFormValues,
} from "@/components/blocks/connection-editor-schema";
import {
  downloadClientFirstTest,
  indexerFirstTest,
  useConnectionEditor,
  type ConnectionEditor,
  type EditorTarget,
} from "@/components/blocks/connection-editor";
import type { GuardId } from "@/components/primitives/unsaved-changes";

const RESOLVER = zodResolver(downloadClientFormSchema);

function usernameOf(values: DownloadClientFormValues): string | null {
  return values.auth_kind === "password" && values.username.trim() ? values.username.trim() : null;
}

// Hidden fields keep what was typed before the auth mode changed; subnet
// auth sends no secret whatever they hold.
function secretOf(values: DownloadClientFormValues): string {
  return values.auth_kind === "subnet" ? "" : values.password;
}

function downloadsDirOf(values: DownloadClientFormValues): string | null {
  return DOWNLOAD_CLIENT_FORMS[values.kind].downloadsDir !== null && values.downloads_dir.trim()
    ? values.downloads_dir.trim()
    : null;
}

function createBody(values: DownloadClientFormValues): CreateDownloadClientRequest {
  return applySecret<CreateDownloadClientRequest>(
    {
      name: values.name,
      kind: values.kind,
      url: values.url,
      auth_kind: values.auth_kind,
      username: usernameOf(values),
      password: null,
      downloads_dir: downloadsDirOf(values),
      path_mappings: values.path_mappings,
      enabled: true,
    },
    "password",
    secretOf(values),
  );
}

function updateBody(
  values: DownloadClientFormValues,
  stored: DownloadClientView,
): UpdateDownloadClientRequest {
  const secret = secretOf(values);
  // Send auth_kind only when the operator changes the auth mode or rotates
  // the secret. Its presence forces the backend's strict credential path
  // (which requires a non-empty secret), so an untouched-secret edit must
  // OMIT it to keep the stored key — the download-client mirror of the
  // indexer's `buildAuthUpdate` omit.
  const sendAuth = values.auth_kind !== stored.auth_kind || secret.trim().length > 0;
  return applySecret<UpdateDownloadClientRequest>(
    {
      name: values.name,
      url: values.url,
      username: usernameOf(values),
      downloads_dir: downloadsDirOf(values),
      path_mappings: values.path_mappings,
      ...(sendAuth ? { auth_kind: values.auth_kind } : {}),
    },
    "password",
    secret,
  );
}

type DownloadClientTarget = EditorTarget<DownloadClientView, DownloadClientKind | undefined>;

export type DownloadClientEditorState = ConnectionEditor<
  DownloadClientFormValues,
  DownloadClientView,
  DownloadClientKind | undefined
>;

/**
 * One download-client editor, saved through the client routes under the guard
 * `guardId`. A blank password or API key keeps a stored one. A new client
 * starts enabled.
 */
export function useDownloadClientEditor({
  guardId,
  listed,
  idle,
  onClosed,
}: {
  guardId: GuardId;
  /** The clients as last read; an open one that leaves the list closes. */
  listed?: readonly DownloadClientView[] | undefined;
  idle?: DownloadClientTarget;
  onClosed?: () => void;
}): DownloadClientEditorState {
  return useConnectionEditor<
    DownloadClientFormValues,
    DownloadClientView,
    DownloadClientKind | undefined
  >({
    resolver: RESOLVER,
    defaults: (target) => downloadClientDefaults(target?.stored ?? target?.seed),
    guardId: () => guardId,
    guardLabel: (target) =>
      target?.stored === undefined
        ? "New download client"
        : `Download client ${target.stored.name}`,
    create: (values) => api.createDownloadClient(createBody(values)),
    update: (values, stored) => api.updateDownloadClient(stored.id, updateBody(values, stored)),
    probeNew: (values) =>
      api.probeDownloadClient({ mode: "new", download_client: createBody(values) }),
    probeStored: (stored) => api.testDownloadClient(stored.id),
    probeChanged: (values, stored) =>
      api.probeDownloadClient({
        mode: "existing",
        id: stored.id,
        changes: updateBody(values, stored),
      }),
    firstTests: (created) => [
      downloadClientFirstTest(created.id),
      ...(created.indexer_id === null ? [] : [indexerFirstTest(created.indexer_id)]),
    ],
    listKey: queryKeys.downloadClients(),
    saveFailed: () => "Failed to save client.",
    listed,
    ...(idle === undefined ? {} : { idle }),
    ...(onClosed === undefined ? {} : { onClosed }),
  });
}
