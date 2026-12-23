import type { paths } from "@/types/api.gen";

export type Method = "get" | "post" | "put" | "patch" | "delete";

/** The addresses the server answers a request of method `M` at. */
export type PathOf<M extends Method> = {
  [P in keyof paths]: paths[P][M] extends undefined ? never : P;
}[keyof paths];

type Operation<M extends Method, P extends PathOf<M>> = NonNullable<paths[P][M]>;

type SuccessStatus = 200 | 201 | 202 | 204;

type AnswerOf<R> = {
  [S in keyof R & SuccessStatus]: R[S] extends { content: infer C } ? C[keyof C] : void;
}[keyof R & SuccessStatus];

/** What a request answers when it succeeds; `void` where the server sends no body. */
export type Answer<M extends Method, P extends PathOf<M>> =
  Operation<M, P> extends { responses: infer R } ? AnswerOf<R> : never;

// The clients leave an `undefined` filter out of the address, so an optional one may be given so.
type Omissible<Q> = { [K in keyof Q]: object extends Pick<Q, K> ? Q[K] | undefined : Q[K] };

type Options<O> = (O extends { parameters: infer P }
  ? { [K in keyof P]: Omissible<P[K]> }
  : never) &
  (O extends { requestBody: { content: { "application/json": infer B } } }
    ? { body: B }
    : unknown) & { signal?: AbortSignal | undefined };

/** A request's last argument, required once the operation needs a parameter or a body. */
export type OptionsArgument<M extends Method, P extends PathOf<M>> =
  object extends Options<Operation<M, P>>
    ? [options?: Options<Operation<M, P>>]
    : [options: Options<Operation<M, P>>];

/** The options of any request, as a client reads them. */
export interface RequestOptions {
  path?: Record<string, string | number>;
  query?: Record<string, string | number | boolean | undefined>;
  body?: unknown;
  signal?: AbortSignal | undefined;
}

/** `template` with each `{name}` replaced by the parameter of that name, percent-encoded. */
export function fillPath(
  template: string,
  params: NonNullable<RequestOptions["path"]> = {},
): string {
  return template.replace(/\{(\w+)\}/g, (_placeholder, name: string) =>
    encodeURIComponent(String(params[name])),
  );
}
