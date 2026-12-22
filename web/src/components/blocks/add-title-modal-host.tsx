/**
 * AddTitleModalHost. Mounted once in the admin shell; it resolves the Add
 * Title modal's open state from two equivalent entry points and renders a
 * single AddTitleModal.
 *
 * The store is the source of truth while open; the URL param only seeds it.
 * This keeps a single modal instance and a single close path.
 */
import { useEffect } from "react";
import { useSearchParams } from "react-router";

import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";
import { AddTitleModal } from "@/components/blocks/add-title/modal";

const ADD_PARAM = "add";
const QUERY_PARAM = "q";

function parseKind(value: string | null): AddTitleKind | null {
  return value === "movie" || value === "series" || value === "artist" ? value : null;
}

export function AddTitleModalHost() {
  const [searchParams, setSearchParams] = useSearchParams();
  const modal = useUiStore((state) => state.addTitleModal);
  const openAddModal = useUiStore((state) => state.openAddModal);
  const closeAddModal = useUiStore((state) => state.closeAddModal);

  const paramKind = parseKind(searchParams.get(ADD_PARAM));

  // A `?add=` deep-link seeds the store, then the store drives the modal. The
  // effect runs only on a param→store transition, so it never fights the
  // store-driven open path.
  useEffect(() => {
    if (paramKind && !modal) {
      openAddModal(paramKind, searchParams.get(QUERY_PARAM) ?? "");
    }
  }, [paramKind, modal, openAddModal, searchParams]);

  const handleOpenChange = (open: boolean) => {
    if (open) {
      return;
    }
    closeAddModal();
    if (searchParams.has(ADD_PARAM) || searchParams.has(QUERY_PARAM)) {
      const next = new URLSearchParams(searchParams);
      next.delete(ADD_PARAM);
      next.delete(QUERY_PARAM);
      setSearchParams(next, { replace: true });
    }
  };

  if (!modal) {
    return null;
  }

  return (
    <AddTitleModal
      key={modal.step === "search" ? `${modal.kind}:${modal.query}` : modal.pick.kind}
      opening={modal}
      open
      onOpenChange={handleOpenChange}
    />
  );
}
