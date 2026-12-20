import type { IndexLetter } from "@/lib/letters";
import { TableCell, TableRow } from "@/components/ui/table";
import { GROUP_CELL } from "@/components/blocks/library-list";

/** A desktop list table's row heading the rows filed under `letter`, `span` columns wide. */
export function LetterRow({ letter, span }: { letter: IndexLetter; span: number }) {
  return (
    <TableRow className="hover:bg-transparent">
      <TableCell colSpan={span} className={GROUP_CELL}>
        {letter}
      </TableCell>
    </TableRow>
  );
}
