/** What a portal title is: the browse lists, title pages and requests name it this way. */
export type PortalKind = "movie" | "series";

export const KIND_LABEL: Readonly<Record<PortalKind, string>> = {
  movie: "Movie",
  series: "Series",
};
