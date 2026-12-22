import type { AgentStatus, AppState, UsagePage } from "../src/shared/contracts.generated";
import { agentState, filterModels, formatContext, formatCost } from "./status";

export const sections = ["Home", "Agents", "Models", "Profiles", "Usage", "Settings", "Tools"] as const;
export type Section = typeof sections[number];
export type Field = {
  label: string;
  flag?: string;
  optional?: boolean;
  secret?: boolean;
  path?: boolean;
  choices?: string[];
  switchChoice?: boolean;
  allowEmpty?: boolean;
};
export type Action = {
  label: string;
  detail?: string;
  args?: string[];
  fields?: Field[];
  children?: Action[];
  confirm?: string;
  preview?: boolean;
  reveal?: boolean;
  activeProfile?: boolean;
  page?: "next" | "first" | "filter";
};

const output = { label: "New file · absolute path", flag: "--output", path: true };
const id = { label: "Profile ID" };
const name = { label: "Display name", flag: "--name" };
const provider = { label: "Provider", flag: "--provider", choices: ["redpill", "phala", "custom"], optional: true };
const url = { label: "Service URL · required for custom", flag: "--url", optional: true };
const key = { label: "API key", flag: "--key-stdin", secret: true };
const activation = " This makes the profile active and may restart protection, ending requests in flight.";
const login: Action = {
  label: "Sign in with an account", args: ["profiles", "login"],
  fields: [id, { ...provider, choices: ["redpill", "phala"] }, { ...name, optional: true },
    { label: "Workspace ID", flag: "--workspace", optional: true },
    { label: "RedPill funding", flag: "--funding", optional: true, choices: ["subscription", "balance"] },
    { label: "Subscription overflow to balance", optional: true, switchChoice: true, choices: ["balance-use", "no-balance-use"] }],
  confirm: "Sign in?" + activation,
};

function profiles(state?: AppState): Action[] {
  const saved = (state?.profiles ?? []).map((profile): Action => ({
    label: profile.name, detail: `${profile.id} · ${profile.provider}${state?.activeProfileId === profile.id ? " · active" : ""}`,
    children: [
      { label: "Profile details", args: ["profiles", "show", profile.id] },
      { label: "Use profile", args: ["profiles", "use", profile.id], confirm: "Switch profile?" + activation },
      { label: "Verify", args: ["profiles", "verify", profile.id], fields: profile.credentialSaved ? [] : [key],
        confirm: "Verify and save this profile?" + activation },
      { label: "Replace API key", args: ["profiles", "verify", profile.id], fields: [key],
        confirm: "Verify and replace the saved key?" + activation },
      { label: "Edit profile", args: ["profiles", "edit", profile.id],
        fields: [{ ...name, optional: true }, provider, url, { ...key, optional: true }],
        confirm: "Save edits? Changing the endpoint or provider requires a new key." + activation },
      { label: "Delete profile", args: ["profiles", "remove", profile.id], confirm: "Delete this profile and its credential?" },
    ],
  }));
  return [...saved, login,
    { label: "Add API key profile", args: ["profiles", "add"], fields: [{ ...id, flag: "--id" }, name, provider, url, key],
      confirm: "Verify and save the key?" + activation },
    { label: "Import profiles", args: ["profiles", "import"], fields: [{ label: "Backup · absolute path", path: true }],
      confirm: "Import unverified profiles without credentials?" },
    { label: "Export profiles", args: ["profiles", "export"], fields: [output], confirm: "Write profile metadata without credentials?" },
  ];
}

function agents(list: AgentStatus[]): Action[] {
  return [...list.map((agent): Action => ({
    label: agent.name, detail: agentState(agent).label,
    children: [
      { label: "Connect or repair", args: ["agents", "connect", agent.id], preview: true,
        fields: [{ label: "Default model ID · see Models", flag: "--model", optional: true }],
        confirm: "Apply these changes? Protection may start." },
      { label: "Disconnect", args: ["agents", "disconnect", agent.id], preview: true, confirm: "Restore this configuration?" },
      { label: "Paths and connection details for all agents", args: ["agents", "list"] },
    ],
  })), { label: "Disconnect all", args: ["agents", "disconnect-all"], confirm: "Restore all managed agent configurations?" }];
}

function usage(page: UsagePage | undefined, filter: string[], cursor?: string): Action[] {
  const rows = (page?.items ?? []).map((item): Action => ({
    label: `${new Date(item.at * 1000).toLocaleString()}   ${item.model ?? item.path}`,
    detail: `${item.agent ?? "Local API"} · ${item.status} · ${formatCost(item.costUsd ?? 0)}`,
    children: [
      { label: "Request and verification", args: ["usage", "show", item.id] },
      { label: "Signed receipt", args: ["usage", "show", item.id, "--receipt"] },
    ],
  }));
  if (page?.nextCursor) rows.push({ label: "Next page", page: "next" });
  if (cursor || filter.length) rows.push({ label: "Reset filters and pagination", page: "first" });
  return [...rows,
    { label: "Filter history", page: "filter", fields: ["since", "until", "agent", "model", "session"].map(field => ({
      label: ["since", "until"].includes(field) ? `${field} · 30m, 7d or Unix time` : `${field} ID`,
      flag: `--${field}`, optional: true,
    })) },
    { label: "Export matching CSV", args: ["usage", "export", ...filter], fields: [output],
      confirm: filter.length ? "Export all matching records? " + filter.join(" ") : "Export all records?" },
    { label: "Clear all history", args: ["usage", "clear"], confirm: "Permanently delete ALL usage and receipts across every filter?" },
  ];
}

function setting(key: string, choices?: string[]): Action {
  const host = key.endsWith("client-host");
  return { label: key, args: ["settings", "set", key], detail: choices?.join(" / "),
    fields: [{ label: host ? "Client host · empty clears" : "New value", choices, allowEmpty: host }],
    confirm: "Apply this setting? It may restart the Local API or protection." };
}

const bool = ["true", "false"];
const settings: Action[] = [
  { label: "Current settings", args: ["settings", "show"] },
  ...["local-api", "web-ui"].map(prefix => ({ label: prefix === "local-api" ? "Local API" : "Web UI", children: [
    ...(prefix === "web-ui" ? [setting("web-ui.enabled", bool)] : []),
    setting(`${prefix}.listen-address`), setting(`${prefix}.port`), setting(`${prefix}.client-host`),
    setting(`${prefix}.allow-network-access`, bool),
  ] })),
  { label: "Notifications", children: ["enabled", "gateway", "local-api", "verification"].map(k => setting(`notifications.${k}`, bool)) },
  setting("connect-on-launch", bool), setting("auto-cli-registration", bool),
  setting("appearance", ["system", "light", "dark"]), setting("update-channel", ["stable", "beta"]),
  { label: "Configuration schema", args: ["settings", "schema"] },
  { label: "Reset settings", args: ["settings", "reset"], confirm: "Stop protection, restore agents, disable web UI and reset settings?" },
];

const access: Action[] = [
  { label: "Show Local API token", args: ["token", "show"], reveal: true, confirm: "Reveal token on screen for 20 seconds?" },
  { label: "Rotate Local API token", args: ["token", "rotate"], confirm: "Immediately revoke the previous token?" },
  { label: "Show web password", args: ["web-ui", "password", "show"], reveal: true, confirm: "Reveal password on screen for 20 seconds?" },
  { label: "Rotate web password", args: ["web-ui", "password", "rotate"], confirm: "Replace password and sign out all browsers?" },
  { label: "Set web password", args: ["settings", "set", "web-ui.password"],
    fields: [{ label: "New password", flag: "--value-stdin", secret: true }], confirm: "Set password and sign out all browsers?" },
  { label: "Clear active credential", args: ["token", "clear-credential"], activeProfile: true, confirm: "Remove the active profile’s stored credential?" },
];

const directory = { label: "Directory · absolute path", flag: "--directory", optional: true, path: true };
const tools: Action[] = [
  { label: "Tokens and credentials", children: access },
  { label: "Doctor", args: ["doctor"] },
  { label: "Export diagnostics", args: ["diagnostics"], fields: [output], confirm: "Write a redacted diagnostics report?" },
  { label: "Open desktop app", args: ["app", "open"], confirm: "Open PAP? This can start protection or enable the web UI." },
  { label: "Open web UI", args: ["app", "open", "--web"], confirm: "Start the service and enable the web UI if needed?" },
  { label: "CLI registration", children: [
    { label: "Check installation", args: ["cli", "status"] },
    { label: "Register CLI", args: ["cli", "install"], fields: [directory], confirm: "Install the CLI registration?" },
    { label: "Unregister CLI", args: ["cli", "uninstall"], fields: [directory], confirm: "Remove registration? TUI requires private-ai-proxy on PATH." },
  ] },
  { label: "Update PAP", args: ["update"], confirm: "Install from the saved channel? The service may restart." },
];

export function actions(section: Section, state: AppState | undefined, list: AgentStatus[], query: string,
  page: UsagePage | undefined, filter: string[], cursor?: string): Action[] {
  switch (section) {
    case "Home": return [
      ...(state ? [
        { label: "Start protection", args: ["start"], activeProfile: true, confirm: "Verify and start protection with the active profile?" },
        { label: "Stop protection", args: ["stop"], confirm: "Stop protection and restore managed agents?" },
        { label: "Restart service", args: ["service", "restart"], confirm: "Restart the service and resume protection?" },
        { label: "Stop service", args: ["service", "stop"], confirm: "Stop the service and restore managed agents?" },
      ] : [
        { label: "Start service", args: ["service", "start"], confirm: "Start the background service? Protection may resume." },
        { label: "Restore agents offline", args: ["stop", "--offline"], confirm: "End the offline session and restore agents?" },
      ]),
      { label: "Service and verification details", args: ["status"] },
      { label: "Enable login service", args: ["service", "enable"], confirm: "Start now, on login and after crashes?" },
      { label: "Disable login service", args: ["service", "disable"], confirm: "Stop the service, restore agents and disable supervision?" },
    ];
    case "Agents": return agents(list);
    case "Profiles": return profiles(state);
    case "Usage": return usage(page, filter, cursor);
    case "Settings": return settings;
    case "Tools": return tools;
    case "Models": return [
      ...filterModels(state?.catalog?.models ?? [], query).map(model => ({
        label: model.id, args: ["models", "show", model.id],
        detail: [model.kind, formatContext(model.contextLength), model.isTee ? "TEE" : ""].filter(Boolean).join(" · "),
      })),
      { label: "Refresh verified catalog", args: ["models", "list", "--refresh"], confirm: "Request a fresh catalog from the verified service?" },
    ];
  }
}
