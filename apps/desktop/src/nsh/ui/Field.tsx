import { View } from "nsh";
import { Input } from "nsh/base";
import { Label } from "./Display";

interface FieldProps {
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  secret?: boolean;
  disabled?: boolean;
  autoFocus?: boolean;
  onSubmit?: () => void;
}

export function Field(props: FieldProps) {
  return (
    <View class="gap-2">
      <Label text={props.label} />
      <Input
        class="w-full rounded-(--radius-control) border border-input bg-card px-3 h-(--height-input) text-sm text-foreground focus:border-ring focus:ring-2 focus:ring-ring/30"
        accessibilityLabel={props.label}
        placeholder={props.placeholder}
        value={props.value}
        masked={props.secret}
        disabled={props.disabled}
        autoFocus={props.autoFocus}
        autoCapitalize="none"
        autoCorrect={false}
        onChange={({ value }) => props.onChange(value)}
        onSubmit={() => props.onSubmit?.()}
      />
    </View>
  );
}
