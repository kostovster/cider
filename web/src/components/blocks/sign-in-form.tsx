import { useEffect, useReducer, useState, useSyncExternalStore, type ReactNode } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { CircleAlert, Clock, ServerCrash, WifiOff, type LucideIcon } from "lucide-react";
import { useForm, type Control, type UseFormReturn } from "react-hook-form";
import { z } from "zod";

import { SetupTokenHelp } from "@/components/blocks/setup-token-help";
import { BrandMark } from "@/components/shell/brand-mark";
import { Button } from "@/components/ui/button";
import { Form, FormControl, FormField, FormItem, FormLabel } from "@/components/ui/form";
import { Input } from "@/components/ui/input";
import { usePageTitle } from "@/hooks/usePageTitle";
import { ApiError, type WaitSecs } from "@/lib/api";
import { formatDuration, MS_PER_SECOND, SECS_PER_MINUTE } from "@/lib/format";
import { readCsrfToken } from "@/lib/session";
import { cn, unreachable } from "@/lib/utils";

const UNAUTHORIZED = 401;
const TOO_MANY_REQUESTS = 429;
const SERVER_ERROR = 500;
const NO_COOKIE =
  "Signed in, but the browser stored no session cookie. Check that you are on the exact address cider is configured for and that cookies aren't blocked.";

const schema = z.object({ username: z.string(), password: z.string(), token: z.string() });

/** What a sign-in sends; `token` is the setup token, empty outside the first run. */
export type SignInValues = z.infer<typeof schema>;

const EMPTY: SignInValues = { username: "", password: "", token: "" };

// When a throttled sign-in may try again, in epoch milliseconds.
type Deadline = number & { readonly __brand: "Deadline" };

function deadlineAfter(wait: WaitSecs): Deadline {
  // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the one place a Deadline is made
  return (Date.now() + wait * MS_PER_SECOND) as Deadline;
}

type SignInFailure =
  | { readonly kind: "credentials" }
  | { readonly kind: "throttled"; readonly until: Deadline; readonly wait: string }
  | { readonly kind: "unreachable" }
  | { readonly kind: "refused"; readonly message: string };

function waitWords(seconds: WaitSecs): string {
  if (seconds < SECS_PER_MINUTE) return seconds === 1 ? "1 second" : `${seconds} seconds`;
  const minutes = Math.ceil(seconds / SECS_PER_MINUTE);
  return minutes === 1 ? "1 minute" : `${minutes} minutes`;
}

function failureOf(error: unknown, refusal: (error: ApiError) => string): SignInFailure {
  if (error instanceof ApiError) {
    if (error.status === UNAUTHORIZED) return { kind: "credentials" };
    if (error.status === TOO_MANY_REQUESTS && error.retryAfter !== undefined) {
      return {
        kind: "throttled",
        until: deadlineAfter(error.retryAfter),
        wait: waitWords(error.retryAfter),
      };
    }
    if (error.status >= SERVER_ERROR) return { kind: "unreachable" };
    return { kind: "refused", message: refusal(error) };
  }
  // `fetch` rejects with a TypeError when the request never gets an answer.
  if (error instanceof TypeError) return { kind: "unreachable" };
  return { kind: "refused", message: error instanceof Error ? error.message : String(error) };
}

function subscribeOnline(onChange: () => void): () => void {
  window.addEventListener("online", onChange);
  window.addEventListener("offline", onChange);
  return () => {
    window.removeEventListener("online", onChange);
    window.removeEventListener("offline", onChange);
  };
}

function useOnline(): boolean {
  return useSyncExternalStore(subscribeOnline, () => navigator.onLine);
}

function useSecondsLeft(until: Deadline | undefined): number {
  const [, tick] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (until === undefined) return undefined;
    const id = setInterval(() => {
      if (Date.now() >= until) clearInterval(id);
      tick();
    }, MS_PER_SECOND);
    return () => clearInterval(id);
  }, [until]);
  return until === undefined ? 0 : Math.max(0, Math.ceil((until - Date.now()) / MS_PER_SECOND));
}

const PANELS = {
  credentials: { icon: CircleAlert, tone: "text-status-failed" },
  throttled: { icon: Clock, tone: "text-status-missing" },
  unreachable: { icon: ServerCrash, tone: "text-status-failed" },
  offline: { icon: WifiOff, tone: "text-status-missing" },
  refused: { icon: CircleAlert, tone: "text-status-failed" },
} as const satisfies Record<string, { icon: LucideIcon; tone: string }>;

function SignInAlert({
  kind,
  lead,
  line,
}: {
  kind: keyof typeof PANELS;
  lead: string;
  line?: string | undefined;
}) {
  const { icon: Icon, tone } = PANELS[kind];
  return (
    <div
      role="alert"
      className="mb-4 grid grid-cols-[20px_minmax(0,1fr)] items-start gap-3 rounded-md border border-border bg-secondary p-3 text-body text-foreground"
    >
      <Icon aria-hidden className={cn("size-5", tone)} />
      <p>
        <span className="font-medium">{lead}</span>
        {line === undefined ? null : ` ${line}`}
      </p>
    </div>
  );
}

const UNREACHABLE = {
  kind: "unreachable",
  lead: "Can't reach cider.",
  line: "The server isn't responding.",
} as const;

function FailurePanel({ failure }: { failure: SignInFailure }) {
  switch (failure.kind) {
    case "credentials":
      return <SignInAlert kind="credentials" lead="Wrong username or password." />;
    case "throttled":
      return (
        <SignInAlert
          kind="throttled"
          lead="Too many attempts."
          line={`Try again in ${failure.wait}.`}
        />
      );
    case "unreachable":
      return <SignInAlert {...UNREACHABLE} />;
    case "refused":
      return <SignInAlert kind="refused" lead={failure.message} />;
    default:
      return unreachable(failure, `Unhandled sign-in failure: ${JSON.stringify(failure)}`);
  }
}

function SignInPanel({ online, shown }: { online: boolean; shown: SignInFailure | null }) {
  if (!online) {
    return (
      <SignInAlert kind="offline" lead="You're offline." line="Connect to a network to sign in." />
    );
  }
  return shown === null ? null : <FailurePanel failure={shown} />;
}

/** The sign-in page: the wordmark and `heading`, on a 400 px card from `lg`, full width below it. */
export function SignInScreen({ heading, children }: { heading: ReactNode; children: ReactNode }) {
  usePageTitle("Sign in");
  return (
    <main className="flex min-h-dvh justify-center bg-background pt-12 pr-[calc(16px+var(--inset-right))] pb-10 pl-[calc(16px+var(--inset-left))] lg:items-center lg:py-12">
      <div className="w-full max-w-100 lg:rounded-xl lg:border lg:border-border lg:bg-card lg:p-8 lg:shadow-card">
        <div className="mb-6 flex h-10 items-center">
          <BrandMark />
        </div>
        <h1 className="mb-6 text-page-title lg:text-section">{heading}</h1>
        {children}
      </div>
    </main>
  );
}

const SUBMIT = "mt-6 h-11 w-full py-0 text-body-m lg:h-9 lg:text-body";

/** The panel for a server that did not answer, and Try again, for a screen that has no form yet. */
export function SignInUnreachable({ onRetry }: { onRetry: () => void }) {
  return (
    <>
      <SignInAlert {...UNREACHABLE} />
      <Button type="button" className={SUBMIT} onClick={onRetry}>
        Try again
      </Button>
    </>
  );
}

interface SignInFormProps {
  /** Sends the values; rejects with the server's answer when it does not sign the visitor in. */
  submit: (values: SignInValues) => Promise<void>;
  /** Runs once the server has signed the visitor in and the session cookie has landed. */
  onSignedIn: () => void;
  /** First run: the form creates the admin account, so it asks for the setup token too. */
  setup?: boolean;
  /** A failure the caller found after `onSignedIn`, shown in the error panel. */
  failure?: string | undefined;
  /** Words a 4xx refusal other than a 401 or a timed 429; the server's message by default. */
  refusal?: ((error: ApiError) => string) | undefined;
}

type SignInAttempt = Pick<SignInFormProps, "submit" | "onSignedIn"> & {
  refusal: (error: ApiError) => string;
  form: UseFormReturn<SignInValues>;
};

function useSignInAttempt({ submit, onSignedIn, refusal, form }: SignInAttempt) {
  const [failure, setFailure] = useState<SignInFailure | null>(null);
  const signIn = async (values: SignInValues) => {
    setFailure(null);
    try {
      await submit(values);
    } catch (error) {
      const next = failureOf(error, refusal);
      setFailure(next);
      if (next.kind === "credentials") {
        form.setValue("password", "");
        form.setError("password", { type: "server" });
      }
      return;
    }
    if (readCsrfToken() === null) {
      setFailure({ kind: "refused", message: NO_COOKIE });
      return;
    }
    onSignedIn();
  };
  return { failure, signIn };
}

const FIELDS = [
  { name: "username", label: "Username", autoComplete: "username" },
  { name: "password", label: "Password", type: "password", autoComplete: "current-password" },
] as const;

const SETUP_FIELDS = [
  FIELDS[0],
  { ...FIELDS[1], autoComplete: "new-password" },
  { name: "token", label: "Setup token", autoComplete: "off" },
] as const;

function SignInFields({ control, setup }: { control: Control<SignInValues>; setup: boolean }) {
  return (
    <div className="flex flex-col gap-4">
      {(setup ? SETUP_FIELDS : FIELDS).map((field, index) => (
        <FormField
          key={field.name}
          control={control}
          name={field.name}
          render={({ field: input }) => (
            <FormItem>
              <FormLabel className="data-[error=true]:text-foreground">{field.label}</FormLabel>
              <FormControl>
                <Input
                  type={"type" in field ? field.type : undefined}
                  autoComplete={field.autoComplete}
                  autoFocus={index === 0}
                  {...input}
                />
              </FormControl>
              {field.name === "token" ? <SetupTokenHelp /> : null}
            </FormItem>
          )}
        />
      ))}
    </div>
  );
}

function submitLabel({
  secondsLeft,
  retry,
  setup,
}: {
  secondsLeft: number;
  retry: boolean;
  setup: boolean;
}): string {
  if (secondsLeft > 0) return `Try again in ${formatDuration(secondsLeft * MS_PER_SECOND)}`;
  if (retry) return "Try again";
  return setup ? "Create admin" : "Sign in";
}

/**
 * The username and password form both sign-in screens render. A failure shows in the panel
 * above the fields until the next attempt: a wrong password is cleared, a throttled sign-in
 * counts down to when it may try again, and the form waits while the browser is offline.
 */
export function SignInForm({
  setup = false,
  failure,
  refusal = (e) => e.message,
  ...rest
}: SignInFormProps) {
  const form = useForm<SignInValues>({ resolver: zodResolver(schema), defaultValues: EMPTY });
  const attempt = useSignInAttempt({ ...rest, refusal, form });
  const online = useOnline();
  const own = attempt.failure;
  const secondsLeft = useSecondsLeft(own?.kind === "throttled" ? own.until : undefined);
  const shown: SignInFailure | null =
    own?.kind === "throttled" && secondsLeft === 0
      ? null
      : (own ?? (failure === undefined ? null : { kind: "refused", message: failure }));
  const busy = form.formState.isSubmitting;
  const throttled = secondsLeft > 0;
  const retry = online && shown?.kind === "unreachable";
  const disabled = busy || throttled || !online;
  const label = submitLabel({ secondsLeft, retry, setup });

  return (
    <Form {...form}>
      <form
        noValidate
        // signIn turns every failure into the panel, so this never rejects.
        onSubmit={(event) => void form.handleSubmit(attempt.signIn)(event)}
      >
        <SignInPanel online={online} shown={shown} />
        <SignInFields control={form.control} setup={setup} />
        <Button type="submit" disabled={disabled} className={SUBMIT}>
          {label}
        </Button>
        <p className="mt-3 text-center text-small text-muted-foreground">
          You stay signed in for 30 days
        </p>
      </form>
    </Form>
  );
}
