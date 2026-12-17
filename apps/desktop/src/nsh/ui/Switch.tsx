import type { JSX } from "nsh";
import { Switch as BaseSwitch } from "nsh/base";

// NSH handles activation and focus. The platform theme sizes the track and thumb.
export function Switch(props: { label: string; checked: boolean; disabled?: boolean; busy?: boolean; onToggle: (checked: boolean) => void }): JSX.Element {
  return (
    <BaseSwitch
      accessibilityLabel={props.label}
      checked={props.checked}
      disabled={props.disabled || props.busy}
      onChange={({ checked }) => props.onToggle(checked)}
      class="rounded-full disabled:opacity-50"
      trackClass="h-(--height-switch) w-(--width-switch) flex-row items-center rounded-full px-(--switch-inset) bg-switch-off checked:bg-primary focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30"
      thumbClass="h-(--height-thumb) w-(--width-thumb) rounded-full bg-white shadow-sm transition-transform checked:translate-x-(--thumb-travel)"
    />
  );
}
