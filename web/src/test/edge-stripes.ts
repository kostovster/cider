// A coloured stripe along an element's edge: a coloured side border, an inset shadow
// offset to one side, a sized pseudo-element, or a thin absolute bar with a fill.
const STRIPE_TOKENS: readonly RegExp[] = [
  /(?:^|:)border-[lrtbxyse]-(?:[1-9]|\[|status-|primary|link|destructive)/,
  /(?:^|:)shadow-\[inset_(?:-?[1-9][\d.]*px_0|0_-?[1-9][\d.]*px)_0_/,
  /(?:^|:)(?:before|after):(?:w|h)-/,
];
const THIN = /^(?:w|h)-(?:px|0\.5|0\.75|\[[1-4]px\])$/;

/** The class names among `classNames` that draw a coloured edge stripe. */
export function edgeStripeClasses(classNames: readonly string[]): string[] {
  const tokens = classNames.filter((name) => STRIPE_TOKENS.some((pattern) => pattern.test(name)));
  const thinBar =
    classNames.includes("absolute") && classNames.some((name) => name.startsWith("bg-"))
      ? classNames.filter((name) => THIN.test(name))
      : [];
  return [...tokens, ...thinBar];
}

/** The edge-stripe class names `root` or any element under it carries. */
export function renderedEdgeStripes(root: Element): string[] {
  return [root, ...root.querySelectorAll("*")].flatMap((element) =>
    edgeStripeClasses([...element.classList]),
  );
}
