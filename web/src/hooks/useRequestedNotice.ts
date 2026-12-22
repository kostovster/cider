import { toast } from "sonner";

import { useCancelRequest } from "@/hooks/useRequestPortal";
import { cancelFailure, type RequestView } from "@/lib/requestApi";

/**
 * Says that a request was made: "Requested “Arrival”", with an Undo that takes it back while
 * it can be. The Undo outlives the page that asked.
 */
export function useRequestedNotice(): (request: RequestView) => void {
  const cancel = useCancelRequest();
  const undo = async ({ id, title }: RequestView) => {
    try {
      await cancel.mutateAsync(id);
      toast.success(`Cancelled “${title}”`);
    } catch (err) {
      toast.error(cancelFailure(err));
    }
  };
  return (request) => {
    toast.success(
      `Requested “${request.title}”`,
      request.action === "cancel"
        ? // Fire-and-forget is safe: undo reports every failure.
          { action: { label: "Undo", onClick: () => void undo(request) } }
        : {},
    );
  };
}
