const CONCURRENCY = 5;

interface RunBulkOptions<Id> {
  ids: Id[];
  action: (id: Id) => Promise<void>;
}

interface RunBulkResult<Id> {
  succeeded: Id[];
  failed: { id: Id; error: unknown }[];
}

/**
 * Runs `action` for every id, at most five at a time, never stopping at a failure,
 * and says which ids failed and why.
 */
export async function runBulk<Id>(opts: RunBulkOptions<Id>): Promise<RunBulkResult<Id>> {
  const { ids, action } = opts;

  const succeeded: Id[] = [];
  const failed: { id: Id; error: unknown }[] = [];
  // One iterator for all workers: each takes the next id nobody has taken.
  const waiting = ids.values();

  async function worker(): Promise<void> {
    for (const id of waiting) {
      try {
        await action(id);
        succeeded.push(id);
      } catch (error) {
        failed.push({ id, error });
      }
    }
  }

  const workers = Array.from({ length: Math.min(CONCURRENCY, ids.length) }, () => worker());
  await Promise.all(workers);

  return { succeeded, failed };
}
