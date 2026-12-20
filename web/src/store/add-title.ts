import type { StateCreator } from "zustand";

import type {
  AlbumCandidateView,
  ArtistCandidateView,
  MovieCandidateView,
  SeriesCandidateView,
} from "@/lib/api";

export type AddTitleKind = "movie" | "series" | "artist";

/** A looked-up title the Add dialog adds, with the kind it adds it as. */
export type AddPick =
  | { kind: "movie"; candidate: MovieCandidateView }
  | { kind: "series"; candidate: SeriesCandidateView }
  | { kind: "artist"; candidate: ArtistCandidateView | AlbumCandidateView };

/** How the modal opens: on its own search for a kind, or on a pick, at the Add dialog. */
export type AddTitleModalState =
  { step: "search"; kind: AddTitleKind; query: string } | { step: "add"; pick: AddPick };

export interface AddTitleModalSlice {
  addTitleModal: AddTitleModalState | null;
  openAddModal: (kind: AddTitleKind, query?: string) => void;
  openAddPick: (pick: AddPick) => void;
  closeAddModal: () => void;
}

export const createAddTitleModalSlice: StateCreator<
  AddTitleModalSlice,
  [],
  [],
  AddTitleModalSlice
> = (set) => ({
  addTitleModal: null,
  openAddModal: (kind, query = "") => set({ addTitleModal: { step: "search", kind, query } }),
  openAddPick: (pick) => set({ addTitleModal: { step: "add", pick } }),
  closeAddModal: () => set({ addTitleModal: null }),
});
