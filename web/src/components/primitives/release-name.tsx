import { Fragment } from "react";

/** A release's name, which may wrap after each dot or underscore. */
export function ReleaseName({ name }: { name: string }) {
  return name.split(/(?<=[._])/).map((part, i) => (
    <Fragment key={i}>
      {i === 0 ? null : <wbr />}
      {part}
    </Fragment>
  ));
}
