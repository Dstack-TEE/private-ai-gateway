// Lucide icons the React Settings used, exported from `lucide-react` 1.87.0
// (`renderToStaticMarkup`, black strokes) so `Icon` tints them.
// Lucide's license: `./icons/LICENSE`.
import { colorScheme, Image } from "nsh";
import type { JSX } from "nsh";
import chevronRight from "./icons/chevron-right.svg";
import externalLink from "./icons/external-link.svg";
import monitor from "./icons/monitor.svg";
import moon from "./icons/moon.svg";
import sun from "./icons/sun.svg";
import x from "./icons/x.svg";

export const icons = { chevronRight, externalLink, monitor, moon, sun, x };
export type IconSource = typeof chevronRight;

/** A Lucide icon in the foreground color, or muted as the original `text-muted-foreground`. */
export function Icon(props: { source: IconSource; size?: number; muted?: boolean }): JSX.Element {
  const color = () => colorScheme() === "dark" ? (props.muted ? "#a3a3a3" : "#fafafa") : (props.muted ? "#737373" : "#0a0a0a");
  return <Image src={props.source} accessibilityElementsHidden style={{ width: props.size ?? 16, height: props.size ?? 16, tintColor: color() }} />;
}
