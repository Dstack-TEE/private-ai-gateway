import { Text, View, type JSX } from "nsh";
import { Button, Divider, Empty, Section } from "./ui";
import { agentsView, followAgents, setServiceStopOffer, stopService } from "./pages/agents";
import { AccessNotice, AgentRow } from "./pages/agent-row";

/** Every supported agent: the detected ones with their connection switch, the rest with their website. */
export function Agents(): JSX.Element {
  followAgents();
  // Until access is granted and detection works, every agent is listed, locked.
  const label = () => agentsView.detectionLabel() ?? (agentsView.problem() ? "Detection unavailable" : undefined);
  const installed = () => agentsView.agents().filter((agent) => agent.installed);
  const missing = () => agentsView.agents().filter((agent) => !agent.installed);
  // Before the first result nothing is known to be missing, so only the loading state shows.
  const listed = () => !label() && !agentsView.detecting();
  const connected = () => installed().filter((agent) => agent.connected).length;
  return (
    <View class="w-full max-w-[920px] self-center gap-5">
      <AccessNotice />
      <If when={agentsView.serviceStopOffered()}>
        <View role="alert" class="flex-row flex-wrap items-center justify-between gap-3 rounded-xl border border-warning/30 bg-warning/10 px-3.5 py-2.5">
          <Text class="min-w-0 flex-1 text-xs text-warning">
            Codex's background service still has the previous settings. Stopping it ends running Codex sessions; it starts again the next time you open Codex.
          </Text>
          <View class="flex-row gap-2">
            <Button label="Later" onPress={() => setServiceStopOffer(false)} />
            <Button label="Stop Codex Service" variant="danger" onPress={() => void stopService()} />
          </View>
        </View>
      </If>
      <Section title={label() ? "Agents" : "Detected"} detail={listed() ? `${connected()} connected` : undefined}>
        <If when={label()} else={
          <If when={installed().length > 0} else={<Empty text={agentsView.detecting() ? "Detecting agents…" : "No agents detected"} />}>
            <Each of={installed()} key={(agent) => agent.id}>
              {(agent, index) => (
                <View>
                  <If when={index() > 0}><Divider /></If>
                  <AgentRow agent={agent()} disabled={agentsView.locked()} />
                </View>
              )}
            </Each>
          </If>
        }>
          <Each of={agentsView.agents()} key={(agent) => agent.id}>
            {(agent, index) => (
              <View>
                <If when={index() > 0}><Divider /></If>
                <AgentRow agent={agent()} detectionLabel={label()} disabled />
              </View>
            )}
          </Each>
        </If>
      </Section>
      <If when={listed() && missing().length > 0}>
        <Section title="Not detected">
          <Each of={missing()} key={(agent) => agent.id}>
            {(agent, index) => (
              <View>
                <If when={index() > 0}><Divider /></If>
                <AgentRow agent={agent()} disabled={agentsView.locked()} />
              </View>
            )}
          </Each>
        </Section>
      </If>
      <If when={listed()}>
        <Text class="mx-0.5 text-xs leading-5 text-muted-foreground">Agents are detected by the configuration folder each one creates on first run, such as ~/.codex, however it was installed. Run a new agent once to list it here; an uninstalled agent stays listed while its folder remains.</Text>
      </If>
    </View>
  );
}
