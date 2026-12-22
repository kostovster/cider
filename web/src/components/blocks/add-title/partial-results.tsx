import { cn } from "@/lib/utils";
import { NOTICE } from "@/components/blocks/add-title/notice";
import { Button } from "@/components/ui/button";

/** Stands over the titles one lookup found while the other failed. */
export function PartialResults({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <div role="alert" className={cn(NOTICE, "mb-2 flex items-center justify-between gap-3")}>
      <p>{message}</p>
      <Button variant="outline" size="sm" className="max-lg:h-11" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}
