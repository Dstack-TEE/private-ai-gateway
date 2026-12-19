// Every Lucide icon the app draws, in one registry: the renderer's pages, its
// Settings and the sidebar. Exported from `lucide-react` (`renderToStaticMarkup`)
// and tinted by `Icon`, so their stroke color does not matter. License: `./icons/LICENSE`.
import ban from "./icons/ban.svg";
import bot from "./icons/bot.svg";
import boxes from "./icons/boxes.svg";
import calendarRange from "./icons/calendar-range.svg";
import chartNoAxesColumn from "./icons/chart-no-axes-column.svg";
import check from "./icons/check.svg";
import chevronDown from "./icons/chevron-down.svg";
import chevronLeft from "./icons/chevron-left.svg";
import chevronRight from "./icons/chevron-right.svg";
import circleHelp from "./icons/circle-help.svg";
import circleStop from "./icons/circle-stop.svg";
import copy from "./icons/copy.svg";
import externalLink from "./icons/external-link.svg";
import eye from "./icons/eye.svg";
import eyeOff from "./icons/eye-off.svg";
import folderLock from "./icons/folder-lock.svg";
import info from "./icons/info.svg";
import layoutGrid from "./icons/layout-grid.svg";
import loaderCircle from "./icons/loader-circle.svg";
import monitor from "./icons/monitor.svg";
import moon from "./icons/moon.svg";
import network from "./icons/network.svg";
import pencil from "./icons/pencil.svg";
import plus from "./icons/plus.svg";
import refreshCw from "./icons/refresh-cw.svg";
import rotateCw from "./icons/rotate-cw.svg";
import search from "./icons/search.svg";
import settings from "./icons/settings.svg";
import shield from "./icons/shield.svg";
import shieldCheck from "./icons/shield-check.svg";
import shieldX from "./icons/shield-x.svg";
import sun from "./icons/sun.svg";
import triangleAlert from "./icons/triangle-alert.svg";
import x from "./icons/x.svg";

export const icons = {
  ban,
  bot,
  boxes,
  calendarRange,
  chartNoAxesColumn,
  check,
  chevronDown,
  chevronLeft,
  chevronRight,
  circleHelp,
  circleStop,
  copy,
  externalLink,
  eye,
  eyeOff,
  folderLock,
  info,
  layoutGrid,
  loaderCircle,
  monitor,
  moon,
  network,
  pencil,
  plus,
  refreshCw,
  rotateCw,
  search,
  settings,
  shield,
  shieldCheck,
  shieldX,
  sun,
  triangleAlert,
  x,
};

/** An icon of `icons`: the module an `.svg` import gives. */
export type IconSource = typeof icons.x;
