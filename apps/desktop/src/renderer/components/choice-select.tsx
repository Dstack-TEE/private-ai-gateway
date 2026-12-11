import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "./ui/select";

type Choice = { value: string; label: string; disabled?: boolean };

/** Shared Select composition for a flat list of choices. */
export function ChoiceSelect({ id, label, value, options, disabled, size, className, onChange }: {
  id?: string;
  label: string;
  value: string;
  options: Choice[];
  disabled?: boolean;
  size?: "sm" | "default";
  className?: string;
  onChange(value: string): void;
}) {
  return <Select items={options} value={value} disabled={disabled}
    onValueChange={(next) => { if (next !== null) onChange(next); }}>
    <SelectTrigger id={id} aria-label={label} size={size} className={className}>
      <SelectValue />
    </SelectTrigger>
    <SelectContent>
      {/* The list is as wide as the field; a longer label ends in an ellipsis and keeps its full text as a tooltip. */}
      <SelectGroup>{options.map((option) => <SelectItem key={option.value} value={option.value} disabled={option.disabled} title={option.label} className="*:first:min-w-0 *:first:shrink"><span className="min-w-0 truncate">{option.label}</span></SelectItem>)}</SelectGroup>
    </SelectContent>
  </Select>;
}
