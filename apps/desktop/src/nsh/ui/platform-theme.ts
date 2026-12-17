import { platform, setTheme, type Theme } from "nsh";
import base from "../theme.json";

// Web uses the manifest theme. Desktop themes override only the differences.
const desktop = {
  macos: {
    theme: {
      "radius-control": "7px", "radius-card": "12px", "radius-nav": "7px", "radius-group": "10px", "radius-dialog": "16px",
      "text-sm": "13px", "text-sm--line-height": "18px", "text-base": "15px", "text-base--line-height": "20px",
      "text-title": "17px", "gap-card": "14px", "height-button": "26px", "height-input": "28px", "height-row": "42px", "height-nav": "30px",
      "width-switch": "32px", "height-switch": "20px", "width-thumb": "16px", "height-thumb": "16px", "thumb-travel": "12px",
    },
    light: { background: "#f6f6f7", sidebar: "#eaeaec", "sidebar-icon": "#367e2e", "sidebar-accent": "#d9dadd", selection: "#dedee2" },
    dark: { background: "#1e1e20", sidebar: "#28282b", card: "#2b2b2e", control: "#414144", "sidebar-icon": "var(--primary)" },
  },
  windows: {
    theme: {
      "radius-control": "4px", "radius-card": "8px", "radius-nav": "4px", "radius-group": "4px", "radius-dialog": "8px",
      "height-input": "32px", "height-row": "56px", "text-title": "22px",
      "width-switch": "40px", "switch-inset": "4px", "width-thumb": "12px", "height-thumb": "12px", "thumb-travel": "20px",
    },
    light: { background: "#f3f3f3", sidebar: "#f3f3f3", "sidebar-accent": "#e6e6e6", "switch-off": "#8a8a8a" },
    dark: { background: "#202020", sidebar: "#202020", card: "#2b2b2b", control: "#373737" },
  },
  linux: {
    theme: {
      "radius-control": "9px", "radius-card": "12px", "radius-nav": "9px", "radius-group": "12px", "radius-dialog": "15px",
      "height-button": "34px", "height-row": "50px", "height-nav": "38px", "text-title": "16px",
      "width-switch": "46px", "height-switch": "26px", "width-thumb": "22px", "height-thumb": "22px", "thumb-travel": "20px",
    },
    light: { background: "#fafafa", sidebar: "#ebebeb", "sidebar-accent": "#d6d6d6", control: "#ebebeb", "control-hover": "#dfdfdf" },
    dark: { background: "#242424", sidebar: "#303030", card: "#353535", control: "#454545" },
  },
} satisfies Record<string, Theme["cssVars"]>;

export type AppearancePlatform = keyof typeof desktop | "web";
export const currentPlatform: AppearancePlatform = platform.os === "macos" || platform.os === "windows" || platform.os === "linux" ? platform.os : "web";

export function applyPlatformTheme(target: AppearancePlatform) {
  if (target === "web") {
    setTheme(null);
    return;
  }
  const overrides = desktop[target];
  setTheme({ cssVars: {
    theme: { ...base.cssVars.theme, ...overrides.theme },
    light: { ...base.cssVars.light, ...overrides.light },
    dark: { ...base.cssVars.dark, ...overrides.dark },
  } });
}
