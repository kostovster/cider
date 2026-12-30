/**
 * secret-field. One component for the per-panel
 * password/"secret set" re-implementations in settings. The hard rule: a blank
 * submit must NEVER blank a stored secret. So the value is OMITTED from the
 * payload entirely when untouched/blank — never sent as an empty string. Fold
 * the field into a request body with `applySecret` (`@/lib/secret`); it adds
 * the key only when the operator actually typed a non-blank value.
 *
 * When `hasSecret` is true, a "Secret set" chip shows the stored secret is
 * intact, and the placeholder tells the operator that leaving it blank keeps
 * the current value.
 *
 * `ref` is the input element's ref.
 */
import { useState, type ReactNode, type Ref } from "react";
import {
  Controller,
  useWatch,
  type Control,
  type FieldPathByValue,
  type FieldValues,
} from "react-hook-form";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { StatusChip } from "@/components/primitives/status-chip";
import { factChip } from "@/lib/status/chip";
import { cn } from "@/lib/utils";

const SECRET_SET = factChip("available", "Secret set");

export interface SecretFieldProps {
  name: string;
  label: string;
  hasSecret: boolean;
  value: string;
  onChange: (value: string) => void;
  className?: string;
  /** Stands at the right end of the label's line. */
  labelAction?: ReactNode;
  ref?: Ref<HTMLInputElement>;
}

export function SecretField({
  name,
  label,
  hasSecret,
  value,
  onChange,
  className,
  labelAction,
  ref,
}: SecretFieldProps) {
  const [revealed, setRevealed] = useState(false);
  const inputId = `secret-${name}`;
  const hintId = `${inputId}-hint`;
  // A stored secret is never sent to the client, so an empty field has nothing
  // to reveal — only a typed value is revealable.
  const revealable = value.length > 0;
  const showRevealed = revealed && revealable;
  return (
    <div className={cn("flex flex-col gap-1.5", className)}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <Label htmlFor={inputId}>{label}</Label>
        {hasSecret ? <StatusChip status={SECRET_SET} /> : null}
        {labelAction ? <span className="ml-auto flex">{labelAction}</span> : null}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Input
          ref={ref}
          id={inputId}
          name={name}
          type={showRevealed ? "text" : "password"}
          autoComplete="off"
          value={value}
          onChange={(event) => onChange(event.target.value)}
          placeholder={hasSecret ? "Leave blank to keep current" : label}
          aria-describedby={hasSecret ? hintId : undefined}
          className={cn("flex-1 basis-32", showRevealed && "font-mono")}
        />
        <Button
          type="button"
          variant="outline"
          className="rounded-md px-[14px] text-xs whitespace-nowrap text-muted-foreground max-lg:h-11"
          disabled={!revealable}
          onClick={() => setRevealed((prev) => !prev)}
        >
          {showRevealed ? "Hide" : "Reveal"}
        </Button>
      </div>
      {hasSecret ? (
        <p id={hintId} className="text-xs text-muted-foreground">
          Leave blank to keep the saved key
        </p>
      ) : null}
    </div>
  );
}

/**
 * A form's secret field with, while a secret is stored, a box that removes it: ticked, the
 * field reads empty and `onClear` runs, which blanks the typed value. `children` follow the box.
 */
export function ClearableSecretField<T extends FieldValues>({
  control,
  name,
  clearName,
  label,
  clearLabel,
  clearAriaLabel,
  hasSecret,
  onClear,
  className,
  labelAction,
  children,
}: {
  control: Control<T>;
  name: FieldPathByValue<T, string>;
  clearName: FieldPathByValue<T, boolean>;
  label: string;
  clearLabel: string;
  clearAriaLabel: string;
  hasSecret: boolean;
  onClear: () => void;
  className?: string;
  labelAction?: ReactNode;
  children?: ReactNode;
}) {
  const clearing = useWatch({ control, name: clearName }) === true;
  return (
    <div className={cn("flex flex-col gap-2", className)}>
      <Controller
        control={control}
        name={name}
        render={({ field }) => (
          <SecretField
            ref={field.ref}
            name={name}
            label={label}
            hasSecret={hasSecret}
            value={clearing ? "" : field.value}
            onChange={field.onChange}
            labelAction={labelAction}
          />
        )}
      />
      {hasSecret ? (
        <Controller
          control={control}
          name={clearName}
          render={({ field }) => (
            <label className="flex min-h-11 items-center gap-2 text-small text-muted-foreground lg:min-h-0">
              <Checkbox
                checked={clearing}
                onCheckedChange={(next) => {
                  field.onChange(next === true);
                  if (next === true) onClear();
                }}
                aria-label={clearAriaLabel}
              />
              {clearLabel}
            </label>
          )}
        />
      ) : null}
      {children}
    </div>
  );
}
