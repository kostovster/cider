import { pickKey } from "@/lib/addTitle";
import { AddTitleModal } from "@/components/blocks/add-title/add-title-modal";
import { useUiStore } from "@/store";

/** The admin shell's one Add dialog, shown while the store's `addTitleModal` holds an opening. */
export function AddTitleModalHost() {
  const opening = useUiStore((state) => state.addTitleModal);
  const close = useUiStore((state) => state.closeAddModal);
  if (opening === null) {
    return null;
  }
  return (
    <AddTitleModal
      key={opening.step === "search" ? `${opening.kind}:${opening.query}` : pickKey(opening.pick)}
      opening={opening}
      onClose={close}
    />
  );
}
