import { useUnsavedChanges } from "@/components/primitives/unsaved-changes";

/** Lists the guard ids holding unsaved edits, or "none", as "Unsaved: …". */
export function DirtyProbe() {
  const { dirty } = useUnsavedChanges();
  const ids = dirty.map((source) => source.id).join(", ");
  return <p>Unsaved: {ids === "" ? "none" : ids}</p>;
}

/** Lists the guard ids holding unsaved edits, joined by ",", in an output labelled "Dirty sources". */
export function DirtyIds() {
  const { dirty } = useUnsavedChanges();
  return <output aria-label="Dirty sources">{dirty.map((source) => source.id).join(",")}</output>;
}
