import type { JSX } from "nsh";
import { Switch as BaseSwitch } from "nsh/base";

/**
 * The React renderer's `Switch` (size default, 44×20) on `nsh/base`'s
 * `Switch`, which owns the press, keys, focus and switch role: a primary
 * track when on, a muted outline when off, and a pill thumb that slides.
 */
export function Switch(props: { label: string; checked: boolean; disabled?: boolean; busy?: boolean; onToggle: (checked: boolean) => void }): JSX.Element {
  return (
    <BaseSwitch
      accessibilityLabel={props.label}
      checked={props.checked}
      disabled={props.disabled || props.busy}
      onChange={({ checked }) => props.onToggle(checked)}
      class="rounded-full disabled:opacity-50"
      trackClass="h-5 w-11 flex-row items-center rounded-full border-2 border-muted-foreground bg-border/90 checked:border-primary checked:bg-primary focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30"
      thumbClass="h-4 w-6 rounded-full bg-background shadow-sm transition-transform checked:translate-x-4 dark:bg-foreground dark:checked:bg-primary-foreground"
    />
  );
}
