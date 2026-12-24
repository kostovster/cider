import { cn } from "@/lib/utils";

// [kit-shadcn] Customized: cider's cd-shimmer sweep in place of the registry's animate-pulse.
function Skeleton({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="skeleton"
      className={cn("cd-shimmer relative overflow-hidden rounded-md bg-accent", className)}
      {...props}
    />
  );
}

export { Skeleton };
