import type { ChipStatus } from "@/lib/status/chip";

export const word = (status: ChipStatus | null) =>
  status === null ? null : { tone: status.tone, word: status.word };
