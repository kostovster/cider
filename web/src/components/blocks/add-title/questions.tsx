import type { ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { zodResolver } from "@hookform/resolvers/zod";
import { ArrowLeft, Plus, X } from "lucide-react";
import { Controller, useForm, type Control } from "react-hook-form";
import { Link } from "react-router";

import {
  addQuestions,
  albumOf,
  obstacleTo,
  pickKind,
  pickTitle,
  type AddLists,
  type Obstacle,
  type Question,
} from "@/lib/addTitle";
import { errorMessage, type RootFolderView } from "@/lib/api";
import { ignoreHeldEnter } from "@/lib/heldEnter";
import { profileWantsLabel } from "@/lib/movieMeta";
import { queries } from "@/lib/queries";
import { cn, unreachable } from "@/lib/utils";
import {
  answersSchema,
  currentAnswers,
  firstAnswers,
  SEASON_CHOICES,
  type AddAnswers,
} from "@/components/blocks/add-title/answers";
import { NOTICE } from "@/components/blocks/add-title/notice";
import {
  ADD_LABEL,
  KIND_COPY,
  pickMeta,
  pickThumb,
} from "@/components/blocks/add-title/pick-words";
import { listsFor } from "@/components/blocks/add-title/send-add";
import { useAddTitle } from "@/components/blocks/add-title/use-add-title";
import { Artwork } from "@/components/primitives/artwork";
import { ErrorState } from "@/components/primitives/error-state";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Segment } from "@/components/primitives/segment";
import { Button } from "@/components/ui/button";
import {
  DialogBody,
  DialogClose,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { settingsHref } from "@/routes/admin/settings/sections";
import type { AddPick } from "@/store/add-title";

interface QuestionsStepProps {
  pick: AddPick;
  phone: boolean;
  /** Back to the search; `null` when the dialog opened on this pick. */
  onBack: (() => void) | null;
  onLeave: () => void;
}

/** What adding the pick has to ask, and the button that adds it. */
export function QuestionsStep({ pick, phone, onBack, onLeave }: QuestionsStepProps) {
  const rootFolders = useQuery(queries.rootFolders());
  const profiles = useQuery(queries.qualityProfiles());
  const metadataProfiles = useQuery({
    ...queries.metadataProfiles(),
    enabled: pick.kind === "artist",
  });
  const error = rootFolders.error ?? profiles.error ?? metadataProfiles.error;
  const heading = (
    <>
      <DialogTitle className="sr-only">{pickTitle(pick)}</DialogTitle>
      <DialogDescription className="sr-only">{pickMeta(pick)}</DialogDescription>
    </>
  );
  if (error !== null) {
    return (
      <div className="p-6">
        {heading}
        <ErrorState
          message={errorMessage(error, "Couldn't load the settings.")}
          onRetry={() => {
            // refetch never rejects; a failure renders this error state again.
            for (const read of [rootFolders, profiles, metadataProfiles]) {
              if (read.isError) {
                void read.refetch();
              }
            }
          }}
        />
      </div>
    );
  }
  // The form starts from the lists, so it waits for them.
  if (!rootFolders.data || !profiles.data || (pick.kind === "artist" && !metadataProfiles.data)) {
    return (
      <div className="flex flex-col gap-4 p-6" aria-busy>
        {heading}
        <Skeleton className="h-21 w-full rounded-md" />
        <Skeleton className="h-9 w-full rounded-md" />
      </div>
    );
  }
  const lists = listsFor(pick, {
    rootFolders: rootFolders.data,
    profiles: profiles.data,
    metadataProfiles: metadataProfiles.data ?? [],
  });
  return (
    <QuestionsForm pick={pick} lists={lists} phone={phone} onBack={onBack} onLeave={onLeave} />
  );
}

function QuestionsForm({
  pick,
  lists,
  phone,
  onBack,
  onLeave,
}: QuestionsStepProps & { lists: AddLists }) {
  const questions = addQuestions(pick, lists);
  const schema = answersSchema(questions, lists);
  const form = useForm<AddAnswers>({
    resolver: zodResolver(schema),
    defaultValues: firstAnswers(lists),
  });
  const { add, adding, refusal } = useAddTitle(pick, { onAdded: onLeave });
  const answers = currentAnswers(questions, lists, form.watch());
  const folder = lists.rootFolders.find(({ id }) => String(id) === answers.rootFolder);
  const obstacle = obstacleTo(pick);
  // Judged at once: a button still off as it appears could not take the focus.
  const ready = obstacle === null && folder?.state === "ready" && schema.safeParse(answers).success;
  return (
    <>
      <PickHeader pick={pick} phone={phone} onBack={onBack} />
      <DialogBody
        className={cn("mx-0 my-0 flex flex-col gap-4", phone ? "px-4 py-4" : "px-6 py-4")}
      >
        <Notices pick={pick} obstacle={obstacle} lists={lists} folder={folder} onLeave={onLeave} />
        {questions.map((question) => (
          <QuestionField
            key={question}
            question={question}
            control={form.control}
            lists={lists}
            answers={answers}
          />
        ))}
        {refusal === null ? null : (
          <p
            role="alert"
            className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
          >
            {refusal}
          </p>
        )}
      </DialogBody>
      <Footer phone={phone} onCancel={onLeave}>
        <Button
          autoFocus
          // handleSubmit catches nothing: the add reports its own failure.
          onClick={() => void form.handleSubmit(add)()}
          onKeyDown={ignoreHeldEnter}
          disabled={!ready || adding}
          className={
            phone ? "h-11 w-full text-body-m" : cn(DESKTOP_ROW_ACTION, "border border-transparent")
          }
        >
          <Plus aria-hidden />
          {adding ? "Adding…" : ADD_LABEL[pickKind(pick)]}
        </Button>
      </Footer>
    </>
  );
}

function PickHeader({
  pick,
  phone,
  onBack,
}: Pick<QuestionsStepProps, "pick" | "phone" | "onBack">) {
  const thumb = pickThumb(pick);
  return (
    <DialogHeader
      chrome={false}
      className={cn("flex-row items-start gap-4 text-left", phone ? "px-4 pt-4" : "px-6 pt-5")}
    >
      <Artwork
        thumb={thumb}
        size="w185"
        lazy
        className={cn(
          "shrink-0 overflow-hidden rounded-md bg-secondary",
          thumb.shape === "poster" ? "h-21 w-14" : "size-14",
          thumb.shape === "round" && "rounded-full",
        )}
        glyphClassName="size-2/5"
      />
      <div className="min-w-0 flex-1">
        <DialogTitle className="text-section">{pickTitle(pick)}</DialogTitle>
        <DialogDescription className={cn("mt-1", phone ? "text-small" : "text-body")}>
          {pickMeta(pick)}
        </DialogDescription>
        {onBack ? (
          <button
            type="button"
            onClick={onBack}
            className="mt-1 -ml-1 inline-flex min-h-11 items-center gap-1.5 rounded-sm px-1 text-small text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring lg:min-h-0"
          >
            <ArrowLeft className="size-3.5" aria-hidden />
            Back to results
          </button>
        ) : null}
      </div>
      {phone ? null : (
        <DialogClose asChild>
          <Button variant="ghost" size="icon" aria-label="Close">
            <X className="size-4" />
          </Button>
        </DialogClose>
      )}
    </DialogHeader>
  );
}

const OBSTACLES: Readonly<Record<Obstacle, string>> = {
  no_tmdb_id: "This result has no TMDB id, so it cannot be added. Try a different match.",
  no_artist: "This release carries no artist credit, so it cannot be added. Try a different match.",
};

const FOLDER_FAULT = {
  missing: "cider can’t find",
  refused: "cider has no access to",
} as const satisfies Record<Exclude<RootFolderView["state"], "ready">, string>;

function Notices({
  pick,
  obstacle,
  lists,
  folder,
  onLeave,
}: {
  pick: AddPick;
  obstacle: Obstacle | null;
  lists: AddLists;
  folder: RootFolderView | undefined;
  onLeave: () => void;
}) {
  if (obstacle !== null) {
    return <p className={NOTICE}>{OBSTACLES[obstacle]}</p>;
  }
  const { noun } = KIND_COPY[pick.kind];
  const link = (to: string, words: string) => (
    <Link to={to} onClick={onLeave} className="font-medium text-foreground underline">
      {words}
    </Link>
  );
  const album = albumOf(pick);
  return (
    <>
      {album === null ? null : (
        <p className="text-small text-muted-foreground">
          This adds {album.artist_name ?? "the artist"} too, and gets only this album.
        </p>
      )}
      {folder === undefined ? (
        <p className={NOTICE}>
          No root folder is configured for {noun}, so this cannot be added yet.{" "}
          {link(settingsHref("library", "root-folders"), "Add one in Settings → Library")}.
        </p>
      ) : folder.state === "ready" ? null : (
        <p className={NOTICE}>
          {FOLDER_FAULT[folder.state]} {folder.path}, so nothing can be added to it yet.{" "}
          {link(settingsHref("library", "root-folders"), "Check it in Settings → Library")}.
        </p>
      )}
      {lists.profiles.length > 0 ? null : (
        <p className={NOTICE}>
          No quality profile is set up for {noun}, so this cannot be added yet.{" "}
          {link(settingsHref("quality", "quality-profiles"), "Add one in Settings → Quality")}.
        </p>
      )}
    </>
  );
}

function options(entries: readonly { readonly id: number; readonly name: string }[]) {
  return entries.map(({ id, name }) => ({ value: String(id), label: name }));
}

function QuestionField({
  question,
  control,
  lists,
  answers,
}: {
  question: Question;
  control: Control<AddAnswers>;
  lists: AddLists;
  answers: AddAnswers;
}) {
  if (question === "seasons") {
    return (
      <Controller
        control={control}
        name="seasons"
        render={({ field }) => (
          <div className="flex flex-col gap-1.5">
            <span aria-hidden className="text-body font-medium">
              Which seasons?
            </span>
            <Segment
              fill
              label="Which seasons?"
              options={SEASON_CHOICES}
              value={field.value}
              onChange={field.onChange}
            />
          </div>
        )}
      />
    );
  }
  return (
    <Controller
      control={control}
      name={question}
      render={({ field }) => {
        const answer = answers[question];
        const { id, label, choices, hint, mono } = selectOf(question, lists, answer);
        return (
          <div className="flex flex-col gap-1.5">
            <Label htmlFor={id}>{label}</Label>
            <Select value={answer} onValueChange={field.onChange}>
              <SelectTrigger id={id} className={cn("w-full", mono && "font-mono")}>
                <SelectValue placeholder="Select…" />
              </SelectTrigger>
              <SelectContent>
                {choices.map((choice) => (
                  <SelectItem key={choice.value} value={choice.value}>
                    {choice.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {hint === null ? null : (
              <span className="text-small text-muted-foreground">{hint}</span>
            )}
          </div>
        );
      }}
    />
  );
}

function selectOf(question: Exclude<Question, "seasons">, lists: AddLists, chosen: string) {
  switch (question) {
    case "rootFolder":
      return {
        id: "add-root-folder",
        label: "Root folder",
        choices: options(lists.rootFolders.map(({ id, path }) => ({ id, name: path }))),
        hint: null,
        mono: true,
      };
    case "qualityProfile": {
      const profile = lists.profiles.find(({ id }) => String(id) === chosen);
      return {
        id: "add-quality-profile",
        label: "Quality profile",
        choices: options(lists.profiles),
        hint: profile === undefined ? null : profileWantsLabel(profile),
        mono: false,
      };
    }
    case "albumTypes":
      return {
        id: "add-album-types",
        label: "Album types",
        choices: options(lists.metadataProfiles),
        hint: null,
        mono: false,
      };
    default:
      return unreachable(question, `Unknown question: ${String(question)}`);
  }
}

function Footer({
  phone,
  onCancel,
  children,
}: {
  phone: boolean;
  onCancel: () => void;
  children: ReactNode;
}) {
  return phone ? (
    <div className="border-t border-border px-4 pt-2 pb-[max(1rem,var(--inset-bottom))]">
      {children}
    </div>
  ) : (
    <div className="flex justify-end gap-2 border-t border-border px-6 py-4">
      <Button variant="outline" className={DESKTOP_ROW_ACTION} onClick={onCancel}>
        Cancel
      </Button>
      {children}
    </div>
  );
}
