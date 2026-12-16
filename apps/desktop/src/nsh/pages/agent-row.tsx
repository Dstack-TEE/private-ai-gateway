import { Image, signal, Text, View, type JSX } from "nsh";
import { Button, Dialog } from "nsh/base";
import { Action } from "../ui";
import claudeCodeIcon from "@lobehub/icons-static-svg/icons/claudecode-color.svg";
import codexIcon from "@lobehub/icons-static-svg/icons/codex-color.svg";
import deepSeekIcon from "@lobehub/icons-static-svg/icons/deepseek-color.svg";
import hermesIcon from "@lobehub/icons-static-svg/icons/hermesagent.svg";
import openCodeIcon from "@lobehub/icons-static-svg/icons/opencode.svg";
import openClawIcon from "@lobehub/icons-static-svg/icons/openclaw-color.svg";
import piIcon from "@lobehub/icons-static-svg/icons/pi.svg";
import ohMyPiIcon from "../../renderer/assets/oh-my-pi.svg";
import type { AgentStatus } from "../../shared/contracts";
import { icons } from "./icons";
import { agentsView, openWebsite, presence, requestAccess, setConnection } from "./agents";
import { Icon, OutlineButton, StateLabel, Toggle } from "./kit";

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

function AgentAttention(props: { agent: AgentStatus; message: string; disabled: boolean }) {
  const open = signal(false);
  const close = () => open.set(false);
  const repair = () => props.disabled ? undefined : props.agent.repairAction;
  const label = () => {
    if (props.agent.authorized) return "Check model";
    if (repair() === "reconnect") return "Reconnect required";
    if (repair() === "disconnect") return "Finish disconnecting";
    return "Check configuration";
  };
  const title = () => props.agent.name + ": " + label();
  return (
    <View>
      <Button accessibilityLabel={title()} class="h-6 flex-row items-center gap-1.5 rounded-full border border-neutral-200 px-2 hover:bg-neutral-100 dark:border-neutral-700 dark:hover:bg-neutral-800" onPress={() => open.set(true)}>
        <View class="size-1.5 rounded-full bg-amber-800 dark:bg-amber-400" />
        <Text class="text-xs text-neutral-900 dark:text-neutral-100">{label()}</Text>
      </Button>
      <If when={open()}>
        <Dialog open accessibilityLabel={title()} onOpenChange={({ open }) => { if (!open) close(); }}
          class="m-auto w-[94%] max-w-md gap-4 rounded-4xl bg-white p-6 shadow-md dark:bg-neutral-900" backdropClass="bg-neutral-950/40">
          <Text role="header" class="text-base font-medium text-neutral-900 dark:text-neutral-50">{title()}</Text>
          <Text class="select-text text-sm text-neutral-600 dark:text-neutral-400">{props.message}</Text>
          <View class="flex-row flex-wrap justify-end gap-2">
            <Action label={repair() ? "Cancel" : "Done"} onPress={close} />
            <If when={repair()}>
              {(action) => <Action kind="primary" label={(action() === "reconnect" ? "Reconnect " : "Disconnect ") + props.agent.name}
                onPress={() => {
                  const connect = action() === "reconnect";
                  close();
                  void setConnection(props.agent, connect);
                }} />}
            </If>
          </View>
        </Dialog>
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
          <If when={note()} else={<StateLabel tone={state().tone} text={state().label} />}>
            {(message) => <AgentAttention agent={props.agent} message={message()} disabled={props.disabled} />}
          </If>
        </View>
      </View>
      <If when={props.agent.installed || props.detectionLabel} else={<OutlineButton label="Website" trailingIcon={icons.externalLink} onPress={() => void openWebsite(props.agent)} />}>
        <Toggle
          label={`${props.agent.name} connection`}
          checked={on()}
          disabled={locked()}
          busy={change() !== undefined}
          onToggle={(checked) => { if (!locked()) void setConnection(props.agent, checked); }}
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
      <View role="status" class="flex-row flex-wrap items-center justify-between gap-3 rounded-xl border border-neutral-200 bg-neutral-100/35 px-3.5 py-2.5 dark:border-white/10 dark:bg-white/5">
        <Icon source={icons.folderLock} muted />
        <Text class="min-w-0 flex-1 text-xs text-neutral-600 dark:text-neutral-300">
          <Text class="font-medium text-neutral-900 dark:text-neutral-100">Home access required. </Text>
          Allow it to detect installed agents and manage the connections you choose. Workspace files are not read.
        </Text>
        <OutlineButton
          icon={agentsView.authorizing() ? icons.loaderCircle : undefined}
          label={agentsView.authorizing() ? "Waiting…" : again() ? "Re-enable" : "Enable"}
          disabled={!agentsView.access() || agentsView.authorizing()}
          onPress={() => void requestAccess()}
        />
      </View>
    </If>
  );
}
