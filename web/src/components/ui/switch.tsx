import type * as React from "react";
import { Switch as SwitchPrimitive } from "radix-ui";

import { cn } from "@/lib/utils";

// [kit-shadcn] Palette A settings .switch: 44x24 from lg and 52x32 below it (.switch.m), an 18px / 26px
// thumb on or off, no shadow; on = --link track, off and thumb colours from the --switch-* tokens
// [kit-shadcn] Added `drawn`: the approved mockups' switch, a 36x20 track with a 16px thumb,
// on = --primary track and --primary-foreground thumb, for the screens bound to them; off is the
// library .sw: no border, the --switch-drawn-track and --switch-drawn-thumb colours.
// [kit-shadcn] Added `target`: the `drawn` track and thumb centred in a 44x44 control, for
// the phone-sized tap targets the mockups draw beside list rows; in px, so it keeps its column
// when the text grows.
function Switch({
  className,
  size = "default",
  ...props
}: React.ComponentProps<typeof SwitchPrimitive.Root> & {
  size?: "sm" | "default" | "drawn" | "target";
}) {
  return (
    <SwitchPrimitive.Root
      data-slot="switch"
      data-size={size}
      className={cn(
        "peer group/switch inline-flex shrink-0 items-center rounded-full border transition-all outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 data-[size=default]:h-8 data-[size=default]:w-13 data-[size=drawn]:h-5 data-[size=drawn]:w-9 data-[size=sm]:h-5 data-[size=sm]:w-[34px] data-[size=target]:relative data-[size=target]:size-[44px] data-[size=target]:rounded-md data-[size=target]:border-0 data-[size=target]:before:absolute data-[size=target]:before:inset-x-[4px] data-[size=target]:before:inset-y-[12px] data-[size=target]:before:rounded-full data-[size=target]:before:border data-[state=checked]:border-transparent data-[state=checked]:bg-link focus-visible:data-[state=checked]:border-ring data-[size=drawn]:data-[state=checked]:bg-primary data-[size=target]:data-[state=checked]:bg-transparent data-[size=target]:data-[state=checked]:before:border-transparent data-[size=target]:data-[state=checked]:before:bg-primary data-[state=unchecked]:border-switch-border data-[state=unchecked]:bg-switch-track data-[size=drawn]:data-[state=unchecked]:border-transparent data-[size=drawn]:data-[state=unchecked]:bg-switch-drawn-track data-[size=target]:data-[state=unchecked]:bg-transparent data-[size=target]:data-[state=unchecked]:before:border-transparent data-[size=target]:data-[state=unchecked]:before:bg-switch-drawn-track lg:data-[size=default]:h-6 lg:data-[size=default]:w-11",
        className,
      )}
      {...props}
    >
      <SwitchPrimitive.Thumb
        data-slot="switch-thumb"
        className={cn(
          "pointer-events-none block rounded-full ring-0 transition-transform group-data-[size=default]/switch:size-6.5 group-data-[size=drawn]/switch:size-4 group-data-[size=target]/switch:relative group-data-[size=target]/switch:size-[16px] data-[state=checked]:bg-switch-thumb-checked group-data-[size=default]/switch:data-[state=checked]:translate-x-5.5 group-data-[size=drawn]/switch:data-[state=checked]:translate-x-4.25 group-data-[size=drawn]/switch:data-[state=checked]:bg-primary-foreground group-data-[size=sm]/switch:data-[state=checked]:size-4 group-data-[size=sm]/switch:data-[state=checked]:translate-x-[15px] group-data-[size=target]/switch:data-[state=checked]:translate-x-[22px] group-data-[size=target]/switch:data-[state=checked]:bg-primary-foreground data-[state=unchecked]:bg-switch-thumb group-data-[size=default]/switch:data-[state=unchecked]:translate-x-[2px] group-data-[size=drawn]/switch:data-[state=unchecked]:translate-x-px group-data-[size=drawn]/switch:data-[state=unchecked]:bg-switch-drawn-thumb group-data-[size=sm]/switch:data-[state=unchecked]:size-3.5 group-data-[size=sm]/switch:data-[state=unchecked]:translate-x-[2px] group-data-[size=target]/switch:data-[state=unchecked]:translate-x-[6px] group-data-[size=target]/switch:data-[state=unchecked]:bg-switch-drawn-thumb lg:group-data-[size=default]/switch:size-4.5",
        )}
      />
    </SwitchPrimitive.Root>
  );
}

export { Switch };
