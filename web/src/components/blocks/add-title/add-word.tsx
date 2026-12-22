import type { AddPick } from "@/store/add-title";

/** What a tap on a looked-up title's row does, or what the library has of it, in one word. */
export function AddWord({ pick, adding }: { pick: AddPick; adding: boolean }) {
  const { library } = pick.candidate;
  if (library === null && !adding) {
    return <span className="shrink-0 text-small text-link">Add</span>;
  }
  const word = library === null ? "Adding…" : library.held ? "In library" : "Already added";
  return <span className="shrink-0 text-small text-muted-foreground">{word}</span>;
}
