import { signal, Text, View, windowSize, type JSX } from "nsh";
import { AgentMark, Button, Icon, IconButton, icons, Sheet, StateLabel, Switch, PressTarget } from "../ui";
import type { AgentStatus } from "../../shared/contracts";
import { agentsView, openWebsite, presence, requestAccess, setConnection } from "./agents";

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
    <View class="max-w-full">
      <PressTarget accessibilityLabel={title()} class="min-h-6 max-w-full flex-row items-center gap-1.5 rounded-full border border-border px-2 hover:bg-accent" onPress={() => open.set(true)}>
        <View class="size-1.5 rounded-full bg-warning" />
        <Text class="shrink text-xs text-foreground">{label()}</Text>
      </PressTarget>
      <If when={open()}>
        <Sheet open title={title()} onClose={close} footer={
          <>
            <Button label={repair() ? "Cancel" : "Done"} onPress={close} />
            <If when={repair()}>
              {(action) => <Button variant="primary" label={(action() === "reconnect" ? "Reconnect " : "Disconnect ") + props.agent.name}
                onPress={() => {
                  const connect = action() === "reconnect";
                  close();
                  void setConnection(props.agent, connect);
                }} />}
            </If>
          </>
        }>
          <Text class="select-text text-sm text-muted-foreground">{props.message}</Text>
        </Sheet>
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
    <View class="flex-row items-center gap-3" classList={{ "px-4 py-3": !props.compact, "grow min-h-9": !!props.compact }}>
      <AgentMark id={props.agent.id} name={props.agent.name} />
      <View class="min-w-0 flex-1 gap-1">
        <View class="flex-row flex-wrap items-center gap-x-2 gap-y-1 @[304px]/agents:justify-between @max-[304px]/agents:flex-col @max-[304px]/agents:items-start">
          <Text class="max-w-full text-sm font-medium text-foreground">{props.agent.name}</Text>
          <If when={note()} else={
            <If when={props.agent.installed || props.detectionLabel}>
              <StateLabel tone={state().tone} text={state().label} />
            </If>
          }>
            {(message) => <AgentAttention agent={props.agent} message={message()} disabled={props.disabled} />}
          </If>
        </View>
      </View>
      <If when={props.agent.installed || props.detectionLabel} else={
        <If when={windowSize().width <= 440} else={
          <Button label="Website" accessibilityLabel={props.agent.name + " website"} trailingIcon={icons.externalLink} onPress={() => void openWebsite(props.agent)} />
        }>
          <IconButton label={props.agent.name + " website"} icon={icons.externalLink} onPress={() => void openWebsite(props.agent)} />
        </If>
      }>
        <Switch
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
      <View role="status" class="flex-row flex-wrap items-center justify-between gap-3 rounded-xl border border-border bg-muted/35 px-3.5 py-2.5">
        <Icon source={icons.folderLock} muted />
        <Text class="min-w-0 flex-1 text-xs text-muted-foreground">
          <Text class="font-medium text-foreground">Home access required. </Text>
          Allow it to detect installed agents and manage the connections you choose. Workspace files are not read.
        </Text>
        <Button
          loading={agentsView.authorizing()}
          label={agentsView.authorizing() ? "Waiting…" : again() ? "Re-enable" : "Enable"}
          disabled={!agentsView.access() || agentsView.authorizing()}
          onPress={() => void requestAccess()}
        />
      </View>
    </If>
  );
}
