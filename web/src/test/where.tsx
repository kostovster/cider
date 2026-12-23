import { useLocation, useNavigate, useNavigationType } from "react-router";

/** The browser's back button. */
export function BrowserBack() {
  const navigate = useNavigate();
  return (
    <button type="button" onClick={() => void navigate(-1)}>
      Browser back
    </button>
  );
}

/** The URL's path, query and hash, for a test to read under the test id `location`. */
export function Location() {
  const { pathname, search, hash } = useLocation();
  return <output data-testid="location">{`${pathname}${search}${hash}`}</output>;
}

/** The URL's query and how the router last navigated, for a test to read. */
export function Where() {
  const location = useLocation();
  return (
    <p data-testid="where">
      {location.search} {useNavigationType()}
    </p>
  );
}
