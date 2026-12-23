import { zodResolver } from "@hookform/resolvers/zod";
import { useQuery } from "@tanstack/react-query";

import { api } from "@/lib/api";
import type { CreateIndexerRequest, IndexerView, UpdateIndexerRequest } from "@/lib/api";
import { isSoulseek } from "@/lib/connections";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import {
  buildAuthUpdate,
  indexerDefaults,
  indexerFormSchema,
  toIndexerAuthInput,
  type IndexerFormValues,
} from "@/components/blocks/connection-editor-schema";
import {
  downloadClientFirstTest,
  indexerFirstTest,
  useConnectionEditor,
  type ConnectionEditor,
  type EditorTarget,
} from "@/components/blocks/connection-editor";
import type { GuardId } from "@/components/primitives/unsaved-changes";

const RESOLVER = zodResolver(indexerFormSchema({ needsFolder: true }));
const RESOLVER_OF_A_CLIENT = zodResolver(indexerFormSchema({ needsFolder: false }));

function indexerCategories(values: IndexerFormValues): string[] {
  return values.kind === "soulseek" ? [] : values.categories.map((c) => c.trim()).filter(Boolean);
}

function createBody(values: IndexerFormValues): CreateIndexerRequest {
  const folder = values.kind === "soulseek" ? values.downloads_dir.trim() : "";
  return {
    name: values.name,
    kind: values.kind,
    url: values.url,
    priority: Number(values.priority),
    enabled: true,
    categories: indexerCategories(values),
    auth: toIndexerAuthInput(values),
    ...(folder === "" ? {} : { downloads_dir: folder }),
  };
}

function updateBody(values: IndexerFormValues, stored: IndexerView): UpdateIndexerRequest {
  const body: UpdateIndexerRequest = {
    name: values.name,
    url: values.url,
    priority: Number(values.priority),
    categories: indexerCategories(values),
  };
  const auth = buildAuthUpdate(values, stored.auth_kind);
  if (auth) {
    body.auth = auth;
  }
  return body;
}

type IndexerTarget = EditorTarget<IndexerView, "new">;

export interface IndexerEditorState extends ConnectionEditor<
  IndexerFormValues,
  IndexerView,
  "new"
> {
  /** Whether an slskd is a download client and not a source yet, so a new source may be its. */
  readonly slskdLacksSource: boolean;
}

/**
 * One indexer editor, saved through the indexer routes under the guard
 * `guardId` names. Priority is not surfaced: a new indexer gets the default, an
 * edit keeps the stored value. A new indexer starts enabled.
 */
export function useIndexerEditor({
  guardId,
  listed,
  idle,
  onClosed,
}: {
  guardId: (target: IndexerTarget | null) => GuardId;
  /** The indexers as last read; an open one that leaves the list closes. */
  listed?: readonly IndexerView[] | undefined;
  idle?: IndexerTarget;
  onClosed?: () => void;
}): IndexerEditorState {
  const clients = useQuery({ ...queries.downloadClients(), refetchInterval: false }).data ?? [];
  const slskdLacksSource = clients.some(
    (client) => isSoulseek(client) && client.indexer_id === null,
  );
  const editor = useConnectionEditor<IndexerFormValues, IndexerView, "new">({
    resolver: slskdLacksSource ? RESOLVER_OF_A_CLIENT : RESOLVER,
    defaults: (target) => indexerDefaults(target?.stored),
    guardId,
    guardLabel: (target) =>
      target?.stored === undefined ? "New indexer" : `Indexer ${target.stored.name}`,
    create: (values) => api.createIndexer(createBody(values)),
    update: (values, stored) => api.updateIndexer(stored.id, updateBody(values, stored)),
    probeNew: (values) => api.probeIndexer({ mode: "new", indexer: createBody(values) }),
    probeStored: (stored) => api.testIndexer(stored.id),
    probeChanged: (values, stored) =>
      api.probeIndexer({ mode: "existing", id: stored.id, changes: updateBody(values, stored) }),
    firstTests: (created) => [
      indexerFirstTest(created.id),
      ...(created.download_client_id === null
        ? []
        : [downloadClientFirstTest(created.download_client_id)]),
    ],
    listKey: queryKeys.indexers(),
    saveFailed: () => "Failed to save indexer.",
    listed,
    ...(idle === undefined ? {} : { idle }),
    ...(onClosed === undefined ? {} : { onClosed }),
  });
  return { ...editor, slskdLacksSource };
}
