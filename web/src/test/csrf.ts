// msw does not store a `Set-Cookie` in jsdom's `document.cookie`, which the client reads to confirm
// a sign-in landed and to send its mutations' CSRF header, so a test sets the cookie by hand.

/** Sets the `cider_csrf` cookie, token `csrf-token`, as a successful sign-in leaves it. */
export function setCsrfCookie(): void {
  document.cookie = "cider_csrf=csrf-token";
}

export function clearCsrfCookie(): void {
  document.cookie = "cider_csrf=; expires=Thu, 01 Jan 1970 00:00:00 GMT";
}
