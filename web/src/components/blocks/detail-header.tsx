import type { ComponentProps, ReactNode } from "react";
import { Link, useParams } from "react-router";
import { useQuery, type QueryKey } from "@tanstack/react-query";
import { Ellipsis, type LucideIcon } from "lucide-react";

import { errorMessage, isNotFound } from "@/lib/api";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { upperFirst } from "@/lib/format";
import { cn } from "@/lib/utils";
import { useBackTo } from "@/hooks/useBackTo";
import { useLayout } from "@/hooks/useLayout";
import { TitleDescription } from "@/components/blocks/title-description";
import { Artwork, type Thumb } from "@/components/primitives/artwork";
import { BackLink } from "@/components/primitives/back-link";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { ErrorState } from "@/components/primitives/error-state";
import { PageTitle } from "@/components/primitives/page-title";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";

/** A header action from `lg`: the drawn 36 px button. */
export const HEADER_ACTION =
  "h-9 px-3.5 py-0 text-body font-medium has-[>svg]:px-3.5 [&_svg:not([class*='size-'])]:size-4";
// A header action below `lg`: a 44 px button that shares the row's width in equal parts. Two
// stand side by side from 360 px; with larger text each takes a row, then wraps its words.
const PHONE_HEADER_ACTION =
  "h-auto min-h-11 flex-[1_1_10rem] px-2 text-body-m font-medium whitespace-normal has-[>svg]:px-2 [&_svg:not([class*='size-'])]:size-5";
/** An icon-only header action from `lg`: 36 px square. */
export const HEADER_ICON = "size-9 [&_svg:not([class*='size-'])]:size-4";
/** An icon-only header action below `lg`: 44 px square. */
export const PHONE_HEADER_ICON = "size-11 [&_svg:not([class*='size-'])]:size-5";
interface DetailHeaderProps {
  art: Thumb;
  title: string;
  meta: ReactNode;
  /** What holds for the title, from what the server serves; `phone` replaces `sentence` below `lg`. */
  state: { sentence: ReactNode; phone?: ReactNode; detail?: ReactNode };
  /** The page's `HeaderMenu`. */
  menu?: ReactNode;
  /** The row of buttons, which is not there without one; `phoneActions` is the row below `lg`. */
  actions: ReactNode;
  phoneActions: ReactNode;
  /** A muted line under the actions, such as when searching starts. */
  note?: ReactNode;
  /** The page's own failed actions (`ActionAlerts`), under the buttons that started them. */
  alerts?: ReactNode;
  /** What the title is about, last in the header; nothing without a text. */
  about?: {
    text: string | null | undefined;
    source?: ComponentProps<typeof TitleDescription>["source"];
  };
  back: { label: string; to: string };
  /** The phone title's size: the page title, or the section size for long titles. */
  phoneTitle?: "page" | "section";
  spacing?: Spacing;
}

type Spacing = "music" | "video";

const STATE_GAP: Readonly<Record<Spacing, string>> = {
  music: "mt-1 lg:mt-2",
  video: "mt-2 lg:mt-3",
};
const DETAIL_SIZE: Readonly<Record<Spacing, string>> = { music: "", video: "lg:text-body" };
const SECTION_GAP: Readonly<Record<Spacing, string>> = { music: "lg:mb-4", video: "lg:mb-3" };

// In px, so the art keeps its size when the text grows; a cover or image is square.
const ART_SHAPE = {
  poster: "h-[132px] w-[88px] rounded-md lg:h-[180px] lg:w-[120px]",
  cover: "size-[88px] rounded-md lg:size-[120px]",
  round: "size-[88px] rounded-full lg:size-[120px]",
} as const;

// An artist has one line under the name, or a second that says what is missing: beside the round
// image they stand at its middle, and longer text starts at its top.
const TEXT_BESIDE: Readonly<Record<Thumb["shape"], string>> = {
  poster: "",
  cover: "",
  round: "flex min-h-[88px] flex-col justify-center lg:min-h-[120px]",
};

/**
 * A detail page's header: the way back with the page's menu, the art and title, what holds for
 * the title, its buttons and what they failed at, and what the title is about.
 */
export function DetailHeader({
  art,
  title,
  meta,
  state,
  menu,
  actions,
  phoneActions,
  note,
  alerts,
  about,
  back,
  phoneTitle = "page",
  spacing = "music",
}: DetailHeaderProps) {
  const phone = useLayout() === "phone";
  const sentence = phone ? (state.phone ?? state.sentence) : state.sentence;
  const buttons = phone ? phoneActions : actions;
  const below = (
    <>
      {buttons ? <div className="mt-4 flex flex-wrap items-center gap-2">{buttons}</div> : null}
      {note ? <p className="mt-2 text-small text-muted-foreground">{note}</p> : null}
      {alerts}
      {about?.text ? (
        <div className="mt-4">
          <TitleDescription text={about.text} source={about.source} />
        </div>
      ) : null}
    </>
  );
  return (
    <header>
      <div className="flex items-center justify-between gap-2 lg:mb-3">
        <BackLink {...back} />
        {menu}
      </div>
      <div className="mt-1 flex items-start gap-4 lg:mt-0 lg:gap-6">
        <Artwork
          thumb={art}
          size="w500"
          lazy={false}
          className={cn(
            "shrink-0 bg-secondary text-section font-semibold text-muted-on-fill",
            ART_SHAPE[art.shape],
          )}
          glyphClassName="size-2/5"
        />
        <div className={cn("min-w-0 flex-1", TEXT_BESIDE[art.shape])}>
          <PageTitle
            className={cn("break-words", phoneTitle === "section" && "max-lg:text-section")}
          >
            {title}
          </PageTitle>
          <div className="mt-1 text-small text-muted-foreground lg:text-body">{meta}</div>
          {sentence ? (
            <div className={cn("text-small lg:text-body-m", STATE_GAP[spacing])}>{sentence}</div>
          ) : null}
          {state.detail ? (
            <p
              className={cn(
                "mt-1 text-small text-muted-foreground empty:hidden",
                DETAIL_SIZE[spacing],
              )}
            >
              {state.detail}
            </p>
          ) : null}
          {phone ? null : below}
        </div>
      </div>
      {phone ? below : null}
    </header>
  );
}

/**
 * A section heading on a detail page, with its count; a cover grid sits 12 px
 * below it on the phone, anything else 8 px, as drawn.
 */
export function SectionHeading({
  title,
  count,
  grid = false,
  spacing = "music",
}: {
  title: string;
  count?: number;
  grid?: boolean;
  spacing?: Spacing;
}) {
  return (
    <div
      className={cn(
        "mt-6 flex items-baseline gap-2 lg:mt-8",
        grid ? "mb-3" : "mb-2",
        SECTION_GAP[spacing],
      )}
    >
      <h2 className="text-subsection font-semibold">{title}</h2>
      {count === undefined ? null : (
        <span className="text-body text-muted-foreground">{count}</span>
      )}
    </div>
  );
}

/** A page's one primary action, drawn only while it can act; `busy` turns it off while it runs. */
export function PrimaryAction({
  phone,
  icon: Icon,
  label,
  busy,
  onAct,
}: {
  phone: boolean;
  icon: LucideIcon;
  label: string;
  busy: boolean;
  onAct: () => void;
}) {
  return (
    // The drawn 1 px transparent edge keeps the label where an outline button's sits.
    <Button
      className={cn(phone ? PHONE_HEADER_ACTION : HEADER_ACTION, "border border-transparent")}
      disabled={busy}
      onClick={onAct}
    >
      <Icon />
      {label}
    </Button>
  );
}

/**
 * A title page's seldom used commands, the `DropdownMenuItem`s given, behind one icon named by
 * `label` at the end of the line with the way back.
 */
export function HeaderMenu({ label, children }: { label: string; children: ReactNode }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        aria-label={label}
        className={cn(
          PHONE_ICON_BUTTON,
          // The dots, not the target around them, end on the page's margin.
          "-mr-[11px] hover:bg-accent data-[state=open]:bg-accent lg:-my-2 lg:-mr-[10px] lg:size-9",
        )}
      >
        <Ellipsis className="size-5.5 lg:size-4" aria-hidden />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" alignOffset={10}>
        {children}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** The header's Find releases; below `lg` nothing where it does not lead the row. */
export function FindReleasesButton({
  phone,
  leads = true,
  onFind,
}: {
  phone: boolean;
  leads?: boolean;
  onFind: () => void;
}) {
  return phone && !leads ? null : (
    <Button
      variant="outline"
      className={phone ? PHONE_HEADER_ACTION : HEADER_ACTION}
      onClick={onFind}
    >
      <FindReleasesIcon />
      {FIND_RELEASES}
    </Button>
  );
}

/** An outline header action: its label as text from `lg`, an icon button named by it below. */
export function HeaderButton({
  phone,
  icon: Icon,
  label,
  ...buttonProps
}: {
  phone: boolean;
  icon: LucideIcon;
  label: string;
} & Omit<ComponentProps<typeof Button>, "children" | "className" | "size" | "variant">) {
  if (phone) {
    return (
      <Button
        variant="outline"
        size="icon"
        className={PHONE_HEADER_ICON}
        aria-label={label}
        {...buttonProps}
      >
        <Icon />
      </Button>
    );
  }
  return (
    <Button variant="outline" className={HEADER_ACTION} {...buttonProps}>
      <Icon />
      {label}
    </Button>
  );
}

/** The failed actions of a page's own, each as an alert under its header, in the given order. */
export function ActionAlerts({
  alerts,
}: {
  alerts: readonly { mutation: { isError: boolean; error: unknown }; fallback: string }[];
}) {
  return (
    <div className="mt-2 empty:hidden">
      {alerts.map(({ mutation, fallback }) =>
        mutation.isError ? (
          <RowError key={fallback} error={mutation.error} fallback={fallback} />
        ) : null,
      )}
    </div>
  );
}

/** A read that failed, as an alert inside the header's lines: the server's message, else `fallback`. */
export function ReadFailed({ error, fallback }: { error: unknown; fallback: string }) {
  return (
    <span role="alert" className="text-status-failed">
      {errorMessage(error, fallback)}
    </span>
  );
}

function DetailHeaderSkeleton({ shape }: { shape: Thumb["shape"] }) {
  return (
    <div aria-hidden data-testid="detail-header-skeleton">
      <Skeleton className="mb-3 h-5 w-24" />
      <div className="flex items-start gap-4 lg:gap-6">
        <Skeleton className={cn("shrink-0", ART_SHAPE[shape])} />
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <Skeleton className="h-8 w-2/3" />
          <Skeleton className="h-4 w-1/3" />
          <Skeleton className="h-5 w-1/2" />
          <Skeleton className="mt-2 h-9 w-48" />
        </div>
      </div>
    </div>
  );
}

interface TitleRead<T> {
  queryKey: QueryKey;
  queryFn: (context: { signal: AbortSignal }) => Promise<T>;
}

/**
 * A detail page's route: reads the title its `:id` names and renders `children` with it, the
 * header's skeleton while it loads, the error with Retry, or "<Noun> not found" with `back`.
 */
export function DetailRoute<T>({
  read,
  shape,
  noun,
  icon,
  back,
  children,
}: {
  read: (id: number) => TitleRead<T>;
  shape: Thumb["shape"];
  noun: string;
  icon: LucideIcon;
  back: { label: string; to: string };
  children: (title: T, id: number) => ReactNode;
}) {
  const id = Number(useParams().id);
  const title = useQuery({ ...read(id), enabled: Number.isInteger(id) });
  const goBack = useBackTo(back.to);
  if (title.isPending && Number.isInteger(id)) {
    return (
      <ContentContainer>
        <DetailHeaderSkeleton shape={shape} />
      </ContentContainer>
    );
  }
  if (title.data !== undefined) {
    return children(title.data, id);
  }
  if (title.error && !isNotFound(title.error)) {
    return (
      <ContentContainer>
        <ErrorState
          title={`Couldn't load this ${noun}`}
          message={errorMessage(title.error, `Failed to load ${noun}.`)}
          // refetch never rejects; a failure renders this error state again.
          onRetry={() => void title.refetch()}
        />
      </ContentContainer>
    );
  }
  return (
    <ContentContainer>
      <EmptyState
        icon={icon}
        title={`${upperFirst(noun)} not found`}
        description={`No ${noun} matches this id.`}
        action={
          <Button asChild variant="outline">
            <Link to={back.to} onClick={goBack}>
              {back.label}
            </Link>
          </Button>
        }
      />
    </ContentContainer>
  );
}
