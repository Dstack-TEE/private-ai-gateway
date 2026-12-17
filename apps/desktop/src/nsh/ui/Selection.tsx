import { Text, View, type JSX } from "nsh";
import { Radio, RadioGroup, Select as BaseSelect } from "nsh/base";
import { Icon } from "./Icon";
import { icons, type IconSource } from "./icons";

interface Option<T extends string> {
  value: T;
  label: string;
  icon?: IconSource;
}

interface SelectionProps<T extends string> {
  label: string;
  value: T | undefined;
  options: readonly Option<T>[];
  disabled?: boolean;
  onChange: (value: T) => void;
}

export function Segmented<T extends string>(props: SelectionProps<T>): JSX.Element {
  return (
    <RadioGroup accessibilityLabel={props.label} class="max-w-full flex-row flex-wrap self-start rounded-(--radius-control) bg-selection p-0.5">
      <Each of={props.options} key={(option) => option.value}>
        {(option) => (
          <Radio
            accessibilityLabel={option().label}
            tooltip={option().icon ? option().label : undefined}
            checked={props.value === option().value}
            disabled={props.disabled}
            onChange={() => {
              if (props.value !== option().value) props.onChange(option().value);
            }}
            class="min-h-7 justify-center rounded-(--radius-control) px-3 hover:bg-border checked:bg-selection-thumb checked:shadow-sm focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
          >
            <If when={option().icon} else={
              <Text class="text-sm text-muted-foreground" classList={{ "text-foreground": props.value === option().value }}>{option().label}</Text>
            }>
              {(source) => <Icon source={source()} muted={props.value !== option().value} />}
            </If>
          </Radio>
        )}
      </Each>
    </RadioGroup>
  );
}

interface SelectProps extends SelectionProps<string> {
  searchable?: boolean;
  placeholder?: string;
}

export function Select(props: SelectProps): JSX.Element {
  const selected = () => props.options.find((option) => option.value === props.value);
  return (
    <View class="min-w-0 gap-3">
      <Text class="text-sm font-medium text-foreground">{props.label}</Text>
      <BaseSelect
        accessibilityLabel={props.label}
        items={props.options.map((option) => ({ value: option.value, title: option.label }))}
        value={props.value}
        disabled={props.disabled}
        searchable={props.searchable ?? props.options.length > 8}
        onChange={({ value }) => props.onChange(value ?? "")}
        offset={4}
        trigger={
          <View class="h-(--height-input) flex-row items-center gap-2 rounded-(--radius-control) border border-input bg-muted px-3 hover:bg-border" classList={{ "opacity-50": !!props.disabled }}>
            <Text class="min-w-0 flex-1 truncate text-sm text-foreground">{selected()?.label ?? props.placeholder ?? props.value ?? ""}</Text>
            <Icon source={icons.chevronDown} muted />
          </View>
        }
        popupClass="rounded-lg border border-border bg-popover shadow-lg"
        itemClass="px-3 py-1.5 text-sm text-popover-foreground hover:bg-accent focus:bg-accent"
      />
    </View>
  );
}
