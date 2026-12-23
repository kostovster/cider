import { Navigate, useLocation } from "react-router";

/** Sends an old path to `to`, where its `?lens=` and `#anchor` still mean what they meant. */
export function RedirectKeepingQuery({ to }: { to: string }) {
  const { search, hash } = useLocation();
  return <Navigate to={`${to}${search}${hash}`} replace />;
}
