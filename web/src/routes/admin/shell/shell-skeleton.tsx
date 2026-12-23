import { Skeleton } from "@/components/ui/skeleton";
import { NAV_ITEMS } from "@/routes/admin/shell/nav-items";
import { SIDEBAR_FRAME } from "@/routes/admin/shell/sidebar-frame";

/** A page's silhouette while its part of the app is on its way. */
export function PageSkeleton() {
  return (
    <div className="flex flex-col gap-4" aria-hidden data-testid="page-skeleton">
      <Skeleton className="h-8 w-48" />
      <Skeleton className="h-64 w-full" />
    </div>
  );
}

/** The shell's silhouette while the admin app is on its way and `GET /api/me` resolves. */
export function ShellSkeleton() {
  return (
    <div className="flex min-h-dvh" aria-hidden data-testid="shell-skeleton">
      <aside className={SIDEBAR_FRAME}>
        <Skeleton className="my-2.5 ml-2 h-5 w-20" />
        <Skeleton className="mt-1 mb-3 h-9 w-full" />
        {NAV_ITEMS.map((item) => (
          <Skeleton key={item.section} className="h-9 w-full" />
        ))}
        <div className="flex-1" />
        <Skeleton className="h-9 w-full" />
      </aside>
      <div className="min-w-0 flex-1 px-4 pt-4 lg:p-8">
        <PageSkeleton />
      </div>
      <div className="fixed inset-x-0 bottom-0 h-[calc(var(--tab-bar-height)+var(--inset-bottom))] border-t border-sidebar-border bg-sidebar lg:hidden" />
    </div>
  );
}
