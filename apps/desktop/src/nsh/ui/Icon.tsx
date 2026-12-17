import { Image, token, type JSX } from "nsh";
import type { IconSource } from "./icons";

/**
 * A Lucide icon of `icons`, tinted the text color (`muted` for secondary
 * text, or `color`) in the appearance shown. Screen readers skip it: the
 * control around it names it.
 */
export function Icon(props: { source: IconSource; size?: number; muted?: boolean; color?: string }): JSX.Element {
  const color = () => props.color ?? token(props.muted ? "muted-foreground" : "foreground");
  return <Image src={props.source} accessibilityElementsHidden style={{ width: props.size ?? 16, height: props.size ?? 16, tintColor: color() }} />;
}
