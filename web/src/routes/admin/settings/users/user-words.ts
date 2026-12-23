import type { UserView } from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { formatRole } from "@/lib/format";

export function keysWord(count: number): string {
  return count === 0 ? "None" : `${count} ${count === 1 ? "key" : "keys"}`;
}

export function apiKeyCount(count: number): string {
  return `${count} API ${count === 1 ? "key" : "keys"}`;
}

export function roleWord(user: UserView): string {
  return user.service_account ? "Service account" : formatRole(user.role);
}

// The server mints API keys for admin accounts only; a service account is one.
export function holdsKeys(user: UserView): boolean {
  return user.service_account || user.role === "admin";
}

export function factsLine(user: UserView): string {
  return user.api_key_count > 0
    ? `${roleWord(user)} · ${apiKeyCount(user.api_key_count)}`
    : roleWord(user);
}

export function phoneLine(user: UserView, you: boolean): string {
  const extra = you
    ? "You"
    : isHousehold(user)
      ? user.auto_approve
        ? "auto-approve"
        : null
      : user.api_key_count > 0
        ? keysWord(user.api_key_count)
        : null;
  return extra === null ? roleWord(user) : `${roleWord(user)} · ${extra}`;
}
