import { PHONE_WIDE_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { useAllowHomeNetwork } from "@/hooks/useAllowHomeNetwork";
import { hostOf } from "@/lib/private-address";
import { cn } from "@/lib/utils";

/**
 * Asks to let cider reach the home network, where the local-network switch alone keeps it from
 * `url`. Its one button turns the switch on, then calls `onAllowed`.
 */
export function HomeNetworkAsk({ url, onAllowed }: { url: string; onAllowed: () => void }) {
  const allow = useAllowHomeNetwork();
  const { host, isMachine } = hostOf(url);
  return (
    <div>
      <div
        role="status"
        className="flex flex-col gap-3 rounded-md border border-border bg-secondary p-3 lg:flex-row lg:items-center lg:justify-between"
      >
        <p className="min-w-0 text-small text-foreground">
          <span className="font-mono wrap-anywhere">{host}</span>{" "}
          {isMachine ? "is the machine cider runs on." : "is on your home network."} cider may not
          reach it yet.
        </p>
        <Button
          type="button"
          variant="outline"
          className={cn(PHONE_WIDE_ACTION, "lg:h-8 lg:min-h-0 lg:w-auto lg:text-body")}
          disabled={allow.isPending}
          onClick={() => allow.mutate(undefined, { onSuccess: onAllowed })}
        >
          {allow.isPending ? "Allowing…" : "Allow home network"}
        </Button>
      </div>
      {allow.isError ? (
        <RowError error={null} fallback="Couldn't allow your home network." />
      ) : null}
    </div>
  );
}
