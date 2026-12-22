import { zodResolver } from "@hookform/resolvers/zod";

import { api } from "@/lib/api";
import type { CreateIndexerRequest, IndexerView, UpdateIndexerRequest } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import {
  buildAuthUpdate,
  indexerDefaults,
  indexerFormSchema,
  toIndexerAuthInput,
  type IndexerFormValues,
} from "@/components/blocks/connection-editor-schema";
import {
  useConnectionEditor,
  type ConnectionEditor,
  type EditorTarget,
} from "@/components/blocks/connection-editor";
import type { GuardId } from "@/components/primitives/unsaved-changes";

const RESOLVER = zodResolver(indexerFormSchema);

function indexerCategories(values: IndexerFormValues): string[] {
  return values.kind === "soulseek" ? [] : values.categories.map((c) => c.trim()).filter(Boolean);
}

function createBody(values: IndexerFormValues): CreateIndexerRequest {
  return {
    name: values.name,
    kind: values.kind,
    url: values.url,
    priority: Number(values.priority),
    enabled: true,
    categories: indexerCategories(values),
    auth: toIndexerAuthInput(values),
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

export type IndexerEditorState = ConnectionEditor<IndexerFormValues, IndexerView, "new">;

/**
 * One indexer editor, saved through the indexer routes under the guard
 * `guardId` names. Priority is not surfaced: a new indexer gets the default, an
 * edit keeps the stored value. A new indexer starts enabled.
 */
export function useIndexerEditor({
  guardId,
  listed,
  idle,
  onSaved,
  onClosed,
}: {
  guardId: (target: IndexerTarget | null) => GuardId;
  /** The indexers as last read; an open one that leaves the list closes. */
  listed?: readonly IndexerView[] | undefined;
  idle?: IndexerTarget;
  onSaved?: () => void;
  onClosed?: () => void;
}): IndexerEditorState {
  return useConnectionEditor<IndexerFormValues, IndexerView, "new">({
    resolver: RESOLVER,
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
    // Else a new indexer reads Unknown until the next re-probe, minutes away.
    healthByTestOnly: true,
    listKey: queryKeys.indexers(),
    saveFailed: () => "Failed to save indexer.",
    listed,
    ...(idle === undefined ? {} : { idle }),
    ...(onSaved === undefined ? {} : { onSaved }),
    ...(onClosed === undefined ? {} : { onClosed }),
  });
}
