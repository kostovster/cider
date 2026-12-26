import type * as React from "react";

import { cn } from "@/lib/utils";

// [kit-shadcn] DS form-controls fidelity: a transparent field on the --input line (palette A .field)
// [kit-shadcn] Palette A .input: no shadow; 14/20 text from lg, 16/24 below it
function Textarea({ className, ...props }: React.ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        "flex field-sizing-content min-h-16 w-full rounded-md border border-input bg-transparent px-3 py-[9px] text-body-m transition-[color,box-shadow] outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-destructive/20 lg:text-body dark:aria-invalid:ring-destructive/40",
        className,
      )}
      {...props}
    />
  );
}

export { Textarea };
