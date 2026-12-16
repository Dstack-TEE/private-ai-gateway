import { Image, Text, View, type JSX } from "nsh";
import claudeCodeIcon from "@lobehub/icons-static-svg/icons/claudecode-color.svg";
import codexIcon from "@lobehub/icons-static-svg/icons/codex-color.svg";
import deepSeekIcon from "@lobehub/icons-static-svg/icons/deepseek-color.svg";
import hermesIcon from "@lobehub/icons-static-svg/icons/hermesagent.svg";
import openCodeIcon from "@lobehub/icons-static-svg/icons/opencode.svg";
import openClawIcon from "@lobehub/icons-static-svg/icons/openclaw-color.svg";
import piIcon from "@lobehub/icons-static-svg/icons/pi.svg";
import ohMyPiIcon from "../../renderer/assets/oh-my-pi.svg";
import { Switch } from "nsh/base";
import type { AgentStatus } from "../../shared/contracts";
import { Action } from "../ui";
import { agentsView, openWebsite, presence, requestAccess, setConnection } from "./agents";
import { StateLabel } from "./kit";

// The React renderer's marks: the same local files, shipped as imported assets.
const AGENT_ICONS: Record<string, typeof codexIcon> = {
  codex: codexIcon,
  "claude-code": claudeCodeIcon,
  dsh: deepSeekIcon,
  opencode: openCodeIcon,
  pi: piIcon,
  "oh-my-pi": ohMyPiIcon,
  hermes: hermesIcon,
  openclaw: openClawIcon,
};

/** The agent's icon on a white tile (Oh My Pi's on black, as its mark needs), or its initials. */
function AgentMark(props: { id: string; name: string }): JSX.Element {
  const icon = () => AGENT_ICONS[props.id];
  return (
    <View class={`size-8 items-center justify-center overflow-hidden rounded-full border border-neutral-200 dark:border-neutral-700 ${props.id === "oh-my-pi" ? "bg-[#0d0d0d]" : "bg-white"}`}>
      <If when={icon()} else={<Text class="text-xs font-bold text-neutral-500">{props.name.slice(0, 2).toUpperCase()}</Text>}>
        {(source) => <Image src={source()} accessibilityElementsHidden class="size-5" style={{ objectFit: "contain" }} />}
      </If>
    </View>
  );
}

/**
 * One agent: its state and a switch that connects it, or a link to its
 * website while it is not installed. A row that needs attention offers the
 * repair the backend names.
 */
export function AgentRow(props: { agent: AgentStatus; disabled: boolean; detectionLabel?: string; compact?: boolean }): JSX.Element {
  const change = () => agentsView.pending()[props.agent.id];
  // Saved or asked for: the switch shows the connection it will have.
  const on = () => change() ?? props.agent.recorded;
  const actionable = () => on() || !props.agent.error;
  const note = () => change() === undefined && !props.detectionLabel ? props.agent.attention ?? props.agent.error : undefined;
  const state = () => presence(props.agent, props.detectionLabel);
  const locked = () => props.disabled || Boolean(props.detectionLabel) || !actionable() || change() !== undefined;
  return (
    <View class={props.compact ? "flex-row items-center gap-3 rounded-lg bg-neutral-50 px-3 py-2.5 dark:bg-neutral-800/50" : "flex-row items-center gap-3 px-4 py-3"}>
      <AgentMark id={props.agent.id} name={props.agent.name} />
      <View class="min-w-0 flex-1 gap-1">
        <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1">
          <Text class="text-sm font-medium text-neutral-900 dark:text-neutral-100">{props.agent.name}</Text>
          <StateLabel tone={state().tone} text={state().label} />
        </View>
        <If when={note()}>
          <Text class="select-text text-xs text-amber-800 dark:text-amber-400">{note()}</Text>
        </If>
        <If when={!props.compact && props.agent.installed && props.agent.configPath}>
          <Text class="truncate font-mono text-[11px] text-neutral-400 dark:text-neutral-500">{props.agent.configPath}</Text>
        </If>
      </View>
      <If when={note() && props.agent.repairAction && !props.disabled}>
        <Action
          label={props.agent.repairAction === "reconnect" ? "Reconnect" : "Disconnect"}
          onPress={() => void setConnection(props.agent, props.agent.repairAction === "reconnect")}
        />
      </If>
      <If when={props.agent.installed || props.detectionLabel} else={<Action label="Website" onPress={() => void openWebsite(props.agent)} />}>
        <Switch
          checked={on()}
          disabled={locked()}
          accessibilityLabel={`${props.agent.name} connection`}
          onChange={({ checked }) => { if (!locked()) void setConnection(props.agent, checked); }}
          class="h-6 w-10 rounded-full"
          trackClass="h-6 w-10 rounded-full bg-neutral-300 dark:bg-neutral-700"
          checkedStyle={{ backgroundColor: "#8BC34A" }}
          thumbClass="m-0.5 size-5 rounded-full bg-white shadow"
        />
      </If>
    </View>
  );
}

/** Explains Home access before the system asks for it. */
export function AccessNotice(): JSX.Element {
  const again = () => agentsView.access() === "reauthorizationRequired";
  return (
    <If when={agentsView.access() !== "authorized"}>
      <View role="status" class="flex-row flex-wrap items-center justify-between gap-3 rounded-xl border border-neutral-200 bg-neutral-50 px-3.5 py-2.5 dark:border-neutral-800 dark:bg-neutral-800/40">
        <Text class="min-w-0 flex-1 text-xs text-neutral-600 dark:text-neutral-300">
          <Text class="font-medium text-neutral-900 dark:text-neutral-100">Home access required. </Text>
          Allow it to detect installed agents and manage the connections you choose. Workspace files are not read.
        </Text>
        <Action
          label={agentsView.authorizing() ? "Waiting…" : again() ? "Re-enable" : "Enable"}
          disabled={!agentsView.access() || agentsView.authorizing()}
          onPress={() => void requestAccess()}
        />
      </View>
    </If>
  );
}
