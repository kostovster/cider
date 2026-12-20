import type { UserView } from "@/lib/api";

/** Whether an account is a household member: one that makes requests, so it carries auto-approve. */
export function isHousehold(user: UserView): boolean {
  return !user.service_account && user.role !== "admin";
}
