import { errorMessage, type ProbeResult as ProbeAnswer } from "@/lib/api";
import { unreachable } from "@/lib/utils";

/**
 * A `/test` answer in plain words: a pass, or a probe that did not pass, each
 * with a plain-language message.
 */
export type ProbeResult =
  | { readonly ok: true; readonly message: string; readonly detail?: string }
  | {
      readonly ok: false;
      /** `slowed` when the site asked cider to slow down, no failure; absent for a failure. */
      readonly tone?: "slowed";
      readonly message: string;
      readonly detail?: string;
    };

export function normalizeProbe(answer: ProbeAnswer): ProbeResult {
  const detail = answer.detail ?? undefined;
  const withDetail = <T extends ProbeResult>(result: T): T =>
    detail ? { ...result, detail } : result;

  switch (answer.status) {
    case "healthy":
      return withDetail({ ok: true, message: "Connection healthy." });
    case "rate_limited":
      return withDetail({ ok: false, tone: "slowed", message: "Slowed down by the site." });
    case "unhealthy":
      return withDetail({ ok: false, message: "Connection failed." });
    default:
      return unreachable(answer.status, `Unhandled probe status: ${JSON.stringify(answer.status)}`);
  }
}

/** Runs a `/test` probe; a request that got no verdict reads as a failed probe with its reason. */
export async function runProbe(probe: () => Promise<ProbeAnswer>): Promise<ProbeResult> {
  try {
    return normalizeProbe(await probe());
  } catch (err) {
    return {
      ok: false,
      message: "Test failed.",
      detail: errorMessage(err, "The test could not reach cider."),
    };
  }
}
