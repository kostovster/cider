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
  const total = ids.length;

  const succeeded: Id[] = [];
  const failed: { id: Id; error: unknown }[] = [];
  let cursor = 0;

  async function worker(): Promise<void> {
    while (cursor < total) {
      const index = cursor;
      cursor += 1;
      // index < total holds (loop guard), so the element is present despite
      // noUncheckedIndexedAccess widening the lookup to `Id | undefined`.
      const id = ids[index] as Id;
      try {
        await action(id);
        succeeded.push(id);
      } catch (error) {
        failed.push({ id, error });
      }
    }
  }

  const workers = Array.from({ length: Math.min(CONCURRENCY, total) }, () => worker());
  await Promise.all(workers);

  return { succeeded, failed };
}
