import type { JSX } from "nsh";
import { Switch as BaseSwitch } from "nsh/base";

// Use the track and thumb geometry from the NSH Switch example.
export function Switch(props: { label: string; checked: boolean; disabled?: boolean; busy?: boolean; onToggle: (checked: boolean) => void }): JSX.Element {
  return (
    <BaseSwitch
      accessibilityLabel={props.label}
      checked={props.checked}
      disabled={props.disabled || props.busy}
      onChange={({ checked }) => props.onToggle(checked)}
      class="rounded-full disabled:opacity-50"
      trackClass="w-11 rounded-full bg-input p-0.5 transition-colors checked:bg-primary focus-visible:ring-3 focus-visible:ring-ring/30"
      thumbClass="size-5 rounded-full bg-background dark:bg-foreground dark:checked:bg-primary-foreground shadow-sm transition-transform checked:translate-x-5"
    />
  );
}
