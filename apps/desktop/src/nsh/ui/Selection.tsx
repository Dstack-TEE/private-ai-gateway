import { Text, token, View, type ImageAsset, type JSX } from "nsh";
import { Radio, RadioGroup, Select as BaseSelect } from "nsh/base";
import { BrandMark } from "./Marks";
import { Icon } from "./Icon";
import { icons, type IconSource } from "./icons";

interface Option<T extends string> {
  value: T;
  label: string;
  icon?: IconSource;
  mark?: ImageAsset;
}

interface SelectionProps<T extends string> {
  label: string;
  value: T | undefined;
  options: readonly Option<T>[];
  disabled?: boolean;
  onChange: (value: T) => void;
}

export function Segmented<T extends string>(props: SelectionProps<T> & { iconOnly?: boolean; fullWidth?: boolean }): JSX.Element {
  return (
    <RadioGroup accessibilityLabel={props.label} class="max-w-full flex-row flex-wrap rounded-2xl bg-muted p-0.5"
      classList={{ "w-full": !!props.fullWidth, "self-start": !props.fullWidth }}>
      <Each of={props.options} key={(option) => option.value}>
        {(option) => (
          <Radio
            accessibilityLabel={option().label}
            tooltip={props.iconOnly ? option().label : undefined}
            checked={props.value === option().value}
            disabled={props.disabled}
            onChange={() => {
              if (props.value !== option().value) props.onChange(option().value);
            }}
            class="flex-row items-center gap-1.5 justify-center rounded-(--radius-control) checked:bg-primary checked:shadow-sm focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
            classList={{
              "min-h-8 min-w-20 flex-1 px-1": !!props.fullWidth,
              "min-h-7 px-3": !props.fullWidth,
              "hover:bg-border": props.value !== option().value,
            }}
          >
            <If when={option().mark}>{(mark) => <BrandMark source={mark()} selected={props.value === option().value} />}</If>
            <If when={option().icon}>
              {(source) => <View class={props.iconOnly ? "" : "hidden sm:flex"}>
                <Icon source={source()} size={props.iconOnly ? 16 : 14} color={token(props.value === option().value ? "primary-foreground" : "muted-foreground")} />
              </View>}
            </If>
            <If when={!props.iconOnly}>
              <Text class="text-sm text-muted-foreground" classList={{ "text-primary-foreground": props.value === option().value }}>{option().label}</Text>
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
  // The trigger stays mounted between selections. Read its current value in the mark's binding.
  renderMark?: (value: () => string) => JSX.Element;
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
            <If when={props.value}>{(value) => props.renderMark?.(value)}</If>
            <Text class="min-w-0 flex-1 truncate text-sm text-foreground">{selected()?.label ?? props.placeholder ?? props.value ?? ""}</Text>
            <Icon source={icons.chevronDown} muted />
          </View>
        }
        popupClass="rounded-lg border border-border bg-popover shadow-lg"
        renderItem={props.renderMark ? (item) => <View class="flex-row items-center gap-2">
          <If when={item.value}>{props.renderMark?.(() => item.value)}</If>
          <Text class="min-w-0 flex-1 truncate text-sm text-popover-foreground">{item.title}</Text>
        </View> : undefined}
        itemClass="px-3 py-1.5 text-sm text-popover-foreground hover:bg-accent focus:bg-accent"
      />
    </View>
  );
}
