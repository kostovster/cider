import { Check, Copy } from "lucide-react";

import { Button } from "@/components/ui/button";
import { FormDescription } from "@/components/ui/form";
import { useCopy } from "@/hooks/useCopy";
import { canCopy } from "@/lib/clipboard";

const TOKEN_COMMAND = "docker compose logs cider 2>&1 | grep bootstrap_token";

/** Where the setup token is, under its field, with the command that prints it. */
export function SetupTokenHelp() {
  const { copied, copy } = useCopy(TOKEN_COMMAND);
  const Icon = copied ? Check : Copy;
  return (
    <div className="flex flex-col gap-2">
      <FormDescription className="text-small">
        It is in cider&apos;s log. With Docker:
      </FormDescription>
      <div className="flex flex-wrap items-center gap-2 rounded-md border border-border bg-background py-1.5 pr-1.5 pl-3">
        <code className="min-w-0 flex-1 basis-48 font-mono text-small wrap-anywhere select-all">
          {TOKEN_COMMAND}
        </code>
        {canCopy() ? (
          <Button
            type="button"
            variant="outline"
            className="h-11 shrink-0 lg:h-8"
            // copy never rejects; a refused one leaves the command to select.
            onClick={() => void copy()}
          >
            <Icon aria-hidden />
            {copied ? "Copied" : "Copy"}
          </Button>
        ) : null}
      </div>
    </div>
  );
}
