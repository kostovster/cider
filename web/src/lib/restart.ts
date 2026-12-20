/** The wait after a save that restarts cider. */
import { api } from "@/lib/api";

const RESTART_POLL_MS = 500;
// The server's default drain bound (`shutdown_timeout_secs`, 60 s) plus 30 s for the boot after it.
const RESTART_DEADLINE_MS = 90_000;
const RESTART_TIMED_OUT = "cider did not come back within 90 seconds; check its logs";

/** Thrown when no restarted cider answers within 90 seconds. */
export class RestartTimedOut extends Error {
  constructor() {
    super(RESTART_TIMED_OUT);
    this.name = "RestartTimedOut";
  }
}

async function bootId(): Promise<string | null> {
  try {
    return (await api.getReady()).boot_id;
  } catch {
    // A refused connection or a 5xx, a proxy's 502 included, means cider is not back yet.
    return null;
  }
}

function pause(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Runs `put`, calls `onRestarting` once it is accepted, then resolves with its
 * answer once a restarted cider answers. Rejects with `put`'s error, or with
 * `RestartTimedOut` after 90 seconds.
 */
export async function saveThenRestart<T>(
  put: () => Promise<T>,
  onRestarting: () => void,
): Promise<T> {
  const before = await bootId();
  const saved = await put();
  onRestarting();
  const deadline = Date.now() + RESTART_DEADLINE_MS;
  for (;;) {
    await pause(RESTART_POLL_MS);
    const now = await bootId();
    if (now !== null && now !== before) break;
    if (Date.now() >= deadline) throw new RestartTimedOut();
  }
  return saved;
}
