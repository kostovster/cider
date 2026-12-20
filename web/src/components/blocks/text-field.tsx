import type { ComponentProps, ReactNode } from "react";
import type { Control, FieldPathByValue, FieldValues } from "react-hook-form";

import {
  FormControl,
  FormDescription,
  FormField,
  FormItem,
  FormLabel,
  FormMessage,
} from "@/components/ui/form";
import { Input } from "@/components/ui/input";

/**
 * A form's text input with its label, an optional `description` and its error message; the
 * other props reach the input.
 */
export function TextField<T extends FieldValues>({
  control,
  name,
  label,
  labelClassName,
  itemClassName,
  description,
  ...inputProps
}: {
  control: Control<T>;
  name: FieldPathByValue<T, string>;
  label: string;
  labelClassName?: string;
  itemClassName?: string;
  description?: ReactNode;
} & Omit<ComponentProps<typeof Input>, "name" | "value" | "onChange" | "onBlur" | "ref">) {
  return (
    <FormField
      control={control}
      name={name}
      render={({ field }) => (
        <FormItem className={itemClassName}>
          <FormLabel className={labelClassName}>{label}</FormLabel>
          <FormControl>
            <Input {...inputProps} {...field} />
          </FormControl>
          {description === undefined ? null : <FormDescription>{description}</FormDescription>}
          <FormMessage />
        </FormItem>
      )}
    />
  );
}
