/** `<main>`'s side padding below `lg`: 16 px plus the device's side insets. */
export const PHONE_GUTTER = "pr-[calc(16px+var(--inset-right))] pl-[calc(16px+var(--inset-left))]";

/** Cancels {@link PHONE_GUTTER}, so a band inside `<main>` spans the phone screen. */
export const PHONE_BLEED = "-mr-[calc(16px+var(--inset-right))] -ml-[calc(16px+var(--inset-left))]";
