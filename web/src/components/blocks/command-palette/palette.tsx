import { useState } from "react";

import { libraryPath } from "@/lib/addTitle";
import { cn } from "@/lib/utils";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLayout } from "@/hooks/useLayout";
import { useUiStore } from "@/store";
import { useEnterKey } from "@/components/blocks/command-palette/enter-key";
import { leadingGroup } from "@/components/blocks/command-palette/lead";
import { LibraryGroup } from "@/components/blocks/command-palette/library-group";
import { useLibrarySearch } from "@/components/blocks/command-palette/library-search";
import { usePaletteCommands } from "@/components/blocks/command-palette/palette-commands";
import {
  ActionsGroup,
  ProviderResults,
  SearchesGroup,
  SettingsGroup,
} from "@/components/blocks/command-palette/palette-groups";
import { usePaletteProviders } from "@/components/blocks/command-palette/palette-providers";
import { KBD } from "@/components/blocks/command-palette/parts";
import { pickValue, wholeValue } from "@/components/blocks/command-palette/rows";
import { useSelection } from "@/components/blocks/command-palette/selection";
import { Command as CommandMenu, CommandInput, CommandList } from "@/components/ui/command";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

const DEBOUNCE_MS = 120;

function PaletteField({
  phone,
  typed,
  onType,
  onClose,
}: {
  phone: boolean;
  typed: string;
  onType: (typed: string) => void;
  onClose: () => void;
}) {
  const field = {
    autoFocus: true,
    value: typed,
    onValueChange: onType,
    placeholder: "Search library, or jump to…",
  };
  if (!phone) {
    return <CommandInput {...field} className="text-body-m" />;
  }
  return (
    <div className="flex shrink-0 items-center gap-2 px-4 pt-3 pb-2">
      <div className="min-w-0 flex-1 [&_[data-slot=command-input-wrapper]]:h-11 [&_[data-slot=command-input-wrapper]]:rounded-lg [&_[data-slot=command-input-wrapper]]:border [&_[data-slot=command-input-wrapper]]:border-input [&_[data-slot=command-input-wrapper]]:px-3 [&_[data-slot=command-input-wrapper]]:py-0 [&_[data-slot=command-input-wrapper]>kbd]:hidden [&_[data-slot=command-input-wrapper]>svg]:text-foreground [&_[data-slot=command-input]]:h-11 [&_[data-slot=command-input]]:text-body-m">
        <CommandInput {...field} />
      </div>
      <button
        type="button"
        onClick={onClose}
        className="h-11 rounded-md px-1 text-body-m text-link outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        Cancel
      </button>
    </div>
  );
}

function PaletteFooter({ enterHint }: { enterHint: string }) {
  return (
    <div className="flex h-10 shrink-0 items-center gap-4 border-t border-border px-4 text-caption text-muted-foreground">
      <span className="flex items-center gap-1">
        <kbd className={KBD}>↑</kbd>
        <kbd className={KBD}>↓</kbd>
        move
      </span>
      <span className="flex items-center gap-1">
        <kbd className={KBD}>↵</kbd>
        {enterHint}
      </span>
    </div>
  );
}

function CommandPaletteBody({ open, onClose }: { open: boolean; onClose: () => void }) {
  const phone = useLayout() === "phone";
  const [typed, setTyped] = useState("");
  const words = useDebouncedValue(typed.trim(), DEBOUNCE_MS);

  const { go, actions, settings } = usePaletteCommands({ words, onClose });
  const library = useLibrarySearch(words);
  const hits = library.hits.map((hit) => ({ ...hit, run: () => go(hit.href) }));
  const answers = usePaletteProviders(words);
  const { providers, searches, picks, firstPick } = answers;

  const [hit] = hits;
  const [action] = actions;
  const [setting] = settings;
  const [search] = searches;
  const leading = leadingGroup(words, { library: hit, actions: action, settings: setting });
  const leader = { library: hit, actions: action, settings: setting, provider: search }[leading];

  const settled = typed.trim() === words && !library.loading;
  const selectable = settled && !answers.asking;
  const { selected, select, menu, hand } = useSelection({
    at: [words, ...providers, selectable].join("/"),
    lead: selectable ? (firstPick ? pickValue(firstPick) : (leader?.value ?? null)) : null,
    values: [
      ...[...hits, ...searches, ...settings, ...actions].map(({ value }) => value),
      ...picks.map(pickValue),
      ...answers.music.map(({ kind }) => wholeValue(kind)),
    ],
  });
  // An Enter that still waits as the palette closes runs nothing.
  const enter = useEnterKey({ settled: open && settled, failed: library.failed, leader });

  const adds = picks.filter((pick) => libraryPath(pick) === null);
  const enterHint = searches.some(({ value }) => value === selected)
    ? "search"
    : adds.some((pick) => pickValue(pick) === selected)
      ? "add"
      : "open";
  const handleType = (next: string) => {
    setTyped(next);
    enter.forget();
  };
  const actionsGroup = <ActionsGroup words={words} actions={actions} />;
  const settingsGroup = <SettingsGroup settings={settings} />;
  return (
    <div className="contents" inert={!open} {...hand}>
      <CommandMenu
        shouldFilter={false}
        loop
        label="Command palette"
        {...menu}
        onKeyDown={enter.onKeyDown}
        className={cn("rounded-none border-none", phone ? "bg-background" : "bg-card")}
      >
        <PaletteField phone={phone} typed={typed} onType={handleType} onClose={onClose} />
        <CommandList className={cn(phone ? "max-h-none flex-1 px-2" : "max-h-[60vh]")}>
          {leading === "actions" ? actionsGroup : null}
          {leading === "settings" ? settingsGroup : null}
          <LibraryGroup
            hits={hits}
            loading={library.loading}
            failed={library.failed}
            onRetry={library.retry}
          />
          <ProviderResults words={words} answers={answers} onSelect={select} onLeave={onClose} />
          <SearchesGroup words={words} searches={searches} selected={selected} />
          {leading === "settings" ? null : settingsGroup}
          {leading === "actions" ? null : actionsGroup}
        </CommandList>
        {phone ? null : <PaletteFooter enterHint={enterHint} />}
      </CommandMenu>
    </div>
  );
}

export function CommandPalette() {
  const open = useUiStore((s) => s.commandPaletteOpen);
  const setOpen = useUiStore((s) => s.setCommandPaletteOpen);
  const layout = useLayout();
  // The palette is drawn until its closing animation ends; opened again before that, it
  // starts anew.
  const [last, setLast] = useState({ open, opening: 0 });
  if (last.open !== open) {
    setLast({ open, opening: open ? last.opening + 1 : last.opening });
  }

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent
        showCloseButton={false}
        data-visual-scope
        className={cn(
          "gap-0 overflow-hidden p-0",
          layout === "desktop"
            ? "top-24 left-content-center max-w-160 translate-y-0 sm:max-w-160"
            : "top-0 left-0 flex h-dvh max-h-none max-w-none translate-x-0 translate-y-0 flex-col rounded-none border-0 bg-background pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) sm:max-w-none [&_[data-slot=command]]:min-h-0 [&_[data-slot=command]]:flex-1",
        )}
      >
        <DialogHeader chrome={false} className="sr-only">
          <DialogTitle>Command palette</DialogTitle>
          <DialogDescription>
            Search your library, add a title, or jump to a page.
          </DialogDescription>
        </DialogHeader>
        <CommandPaletteBody key={last.opening} open={open} onClose={() => setOpen(false)} />
      </DialogContent>
    </Dialog>
  );
}
