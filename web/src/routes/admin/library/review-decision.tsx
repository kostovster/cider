import { useMutation, useQueryClient, type UseMutationResult } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, ApiError, errorMessage } from "@/lib/api";
import type { ReviewDecisionRequest, ReviewDecisionView, ReviewItemView } from "@/lib/api";
import { upperFirst } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import {
  folderName,
  refusalSummary,
  refusedCandidateId,
  type ReviewCandidate,
} from "@/lib/scanReview";
import { unreachable } from "@/lib/utils";
import { AdoptionDetail } from "@/routes/admin/library/review-adoption";
import type { ShownRefusal } from "@/routes/admin/library/review-evidence";

// The router's time limit answers this code; the decision may still finish.
const TIMED_OUT_CODE = "timeout";
const DECISION_FAILED = "The decision failed.";
const REFUSED_FOR_CANDIDATE = "Refused for this candidate";
const NO_CANDIDATE = "No candidate to adopt";

interface Decision {
  body: ReviewDecisionRequest;
  done: string;
  priorRefusalAt: number | null;
}

type DecisionState =
  | { status: "idle" }
  | { status: "pending" }
  | { status: "failed"; error: Error; decision: Decision };

function decisionState(
  decide: UseMutationResult<ReviewDecisionView, Error, Decision>,
): DecisionState {
  if (decide.isPending) return { status: "pending" };
  if (decide.isError) return { status: "failed", error: decide.error, decision: decide.variables };
  return { status: "idle" };
}

function liveRefusal(error: Error, decision: Decision): ShownRefusal {
  const timedOut = error instanceof ApiError && error.code === TIMED_OUT_CODE;
  return {
    kind: timedOut ? "running" : decision.body.action === "skip" ? "skip" : "adopt",
    summary: upperFirst(errorMessage(error, DECISION_FAILED)),
    refusedAt: null,
  };
}

function shownRefusal(item: ReviewItemView, decision: DecisionState): ShownRefusal | null {
  if (decision.status === "pending") return null;
  const last = item.last_refusal ?? null;
  if (decision.status === "failed") {
    // A refusal the row recorded after the decision started is that decision's
    // own outcome, the timed-out one included, so it replaces the live error.
    const recordedSince = last !== null && last.refused_at !== decision.decision.priorRefusalAt;
    if (!recordedSince) return liveRefusal(decision.error, decision.decision);
  }
  if (last === null) return null;
  return {
    kind: "adopt",
    summary: refusalSummary(last, item.candidates),
    refusedAt: last.refused_at,
  };
}

function announce(view: ReviewDecisionView, { done }: Decision): void {
  switch (view.state) {
    case "album_adopted":
      toast.success(`Adopted ${view.artist} – ${view.title}`, {
        description: <AdoptionDetail adoption={view} />,
      });
      return;
    case "adopted":
    case "skipped":
      toast.success(done);
      return;
    default:
      return unreachable(view, `unknown review decision: ${JSON.stringify(view)}`);
  }
}

interface ReviewDecision {
  // The live refusal of a refused decision, else the row's kept one.
  readonly refusal: ShownRefusal | null;
  readonly refusedId: string | null;
  readonly adoptReason: string | null;
  readonly pending: boolean;
  readonly handleAdopt: () => void;
  readonly handleSkip: () => void;
}

/**
 * Adopt `picked` or Skip `item`: a success toasts what it did and the queue is
 * read again; a refusal shows on the row, never as a toast.
 */
export function useReviewDecision(
  item: ReviewItemView,
  picked: ReviewCandidate | undefined,
): ReviewDecision {
  const queryClient = useQueryClient();
  const decide = useMutation({
    mutationFn: ({ body }: Decision) => api.applyScanReview(body),
    onSuccess: announce,
    // Returned, not voided: the mutation awaits the refetch, so the buttons stay
    // disabled until the queue no longer lists a decided row.
    onSettled: () => queryClient.invalidateQueries({ queryKey: queryKeys.scanReview() }),
  });
  const priorRefusalAt = item.last_refusal?.refused_at ?? null;
  const refusedId = refusedCandidateId(item);
  const adoptReason =
    picked === undefined ? NO_CANDIDATE : picked.id === refusedId ? REFUSED_FOR_CANDIDATE : null;

  return {
    refusal: shownRefusal(item, decisionState(decide)),
    refusedId,
    adoptReason,
    pending: decide.isPending,
    handleAdopt: () => {
      if (adoptReason !== null || picked === undefined || decide.isPending) return;
      decide.mutate({
        body: { item_id: item.id, action: "adopt", candidate_id: picked.id },
        done: `Adopted ${picked.title}`,
        priorRefusalAt,
      });
    },
    handleSkip: () => {
      if (decide.isPending) return;
      decide.mutate({
        body: { item_id: item.id, action: "skip" },
        done: `Skipped ${folderName(item)}`,
        priorRefusalAt,
      });
    },
  };
}
