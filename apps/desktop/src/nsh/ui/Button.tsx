// The React renderer's `Button` (`components/ui/button.tsx`, shadcn/ui's) on
// `nsh/base`'s `Button`, which owns the press, keys, focus, disabled and busy
// states and the button role; the look is the theme's tokens.
import { Text, token, View, type ImageAsset, type JSX } from "nsh";
import { Button as BaseButton, type ButtonProps } from "nsh/base";
import { BrandMark } from "./Marks";
import { Icon } from "./Icon";
import { icons, type IconSource } from "./icons";

export type ButtonVariant = "primary" | "danger" | "outline" | "link" | "ghost";
export type ButtonSize = "xs" | "sm" | "md";

const FOCUS = "focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30";

/** For clickable rows whose content and layout are owned by the page. */
export function PressTarget(props: ButtonProps) {
  return <BaseButton {...props} class={`focus-visible:ring-2 focus-visible:ring-ring ${props.class ?? ""}`} />;
}

const VARIANT: Record<ButtonVariant, string> = {
  primary: "bg-primary hover:bg-primary-hover",
  danger: "bg-destructive/10 hover:bg-destructive/20 dark:bg-destructive/20 dark:hover:bg-destructive/30",
  outline: "border-border bg-card hover:bg-accent shadow-xs",
  link: "",
  ghost: "hover:bg-muted dark:hover:bg-muted/50",
};

const LABEL: Record<ButtonVariant, string> = {
  primary: "text-primary-foreground",
  danger: "text-destructive",
  outline: "text-foreground",
  link: "text-success group-hover:underline",
  ghost: "text-foreground",
};

const ICON_COLOR = { primary: "primary-foreground", danger: "destructive", outline: "foreground", link: "success", ghost: "foreground" } as const;

const SIZE: Record<ButtonSize, string> = {
  xs: "h-6 gap-1 px-2.5",
  sm: "h-(--height-button) gap-1 px-3",
  md: "h-9 gap-1.5 px-3",
};

/**
 * A labelled button: `outline` by default, `primary` for the main action,
 * `danger` for a destructive one, `ghost` and `link` for quiet ones. While
 * `loading` it is busy and refuses presses, a spinner in place of its icon.
 */
export function Button(props: {
  label: string;
  onPress: () => void;
  variant?: ButtonVariant;
  size?: ButtonSize;
  disabled?: boolean;
  loading?: boolean;
  accessibilityLabel?: string;
  icon?: IconSource;
  mark?: ImageAsset;
  trailingIcon?: IconSource;
}): JSX.Element {
  const variant = () => props.variant ?? "outline";
  const size = () => props.size ?? "sm";
  const iconSize = () => (size() === "xs" ? 12 : 16);
  const iconColor = () => token(ICON_COLOR[variant()]);
  return (
    <BaseButton
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      disabled={props.disabled || props.loading}
      busy={props.loading}
      onPress={() => props.onPress()}
      class={`group min-w-0 max-w-full shrink-0 flex-row items-center justify-center rounded-(--radius-control) border border-transparent disabled:opacity-50 ${FOCUS} ${SIZE[size()]} ${VARIANT[variant()]}`}
    >
      <If when={props.loading} else={<>
        <If when={props.mark}>{(mark) => <BrandMark source={mark()} />}</If>
        <If when={props.icon}>{(icon) => <Icon source={icon()} size={iconSize()} color={iconColor()} />}</If>
      </>}>
        <View class="animate-spin motion-reduce:animate-none">
          <Icon source={icons.loaderCircle} size={iconSize()} color={iconColor()} />
        </View>
      </If>
      <Text class={`min-w-0 shrink truncate font-medium ${size() === "xs" ? "text-xs" : "text-sm"} ${LABEL[variant()]}`}>{props.label}</Text>
      <If when={props.trailingIcon}>{(icon) => <Icon source={icon()} size={size() === "xs" ? 12 : 14} color={iconColor()} />}</If>
    </BaseButton>
  );
}

const ICON_BUTTON_SIZE = { default: "size-9", sm: "size-8", xs: "size-6" } as const;

/** A round outline (or `ghost`) button with only an icon; its label names it and is its tooltip. */
export function IconButton(props: { label: string; icon: IconSource; size?: keyof typeof ICON_BUTTON_SIZE; ghost?: boolean; disabled?: boolean; onPress: () => void }): JSX.Element {
  return (
    <BaseButton
      accessibilityLabel={props.label}
      tooltip={props.label}
      disabled={props.disabled}
      onPress={() => props.onPress()}
      class={`shrink-0 items-center justify-center rounded-full border border-transparent disabled:opacity-50 ${FOCUS} ${ICON_BUTTON_SIZE[props.size ?? "default"]} ${props.ghost ? VARIANT.ghost : `${VARIANT.outline} shadow-xs`}`}
    >
      <Icon source={props.icon} size={props.size === "xs" ? 12 : 16} />
    </BaseButton>
  );
}
