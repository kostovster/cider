/**
 * The hard rule behind the
 * secret-field: a blank submit must never blank a stored secret. `applySecret`
 * folds a secret field's value into a request body, OMITTING the key entirely
 * when the value is blank (whitespace-only counts as blank) — never sending an
 * empty string.
 */
export function applySecret<T extends Record<string, unknown>>(
  payload: T,
  name: string,
  value: string,
): T {
  if (value.trim() === "") {
    return payload;
  }
  return { ...payload, [name]: value };
}
