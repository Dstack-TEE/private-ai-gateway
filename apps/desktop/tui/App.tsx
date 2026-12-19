import { cleanup, keymap, mount, resource, signal, Scroll, Text, View, type InputRef, type JSX } from "nsh";
import { Input, Tab, Tabs } from "nsh/base";
import { Application } from "nsh/desktop";
import { PapTui } from "pap-tui";
import {
  agentState,
  filterModels,
  formatContext,
  formatCost,
  formatCount,
  formatSince,
  parseSnapshot,
  type Snapshot,
  type Status,
  type Tone,
} from "./status";

/** How often the screen reads the background service again. */
const REFRESH_MS = 5000;

const SECTIONS = [
  { id: "overview", key: "1", label: "Overview" },
  { id: "agents", key: "2", label: "Agents" },
  { id: "models", key: "3", label: "Models" },
] as const;
type Section = (typeof SECTIONS)[number]["id"];

const TONE_CLASS: Record<Tone, string> = {
  success: "text-green-600",
  warning: "text-yellow-600",
  danger: "text-destructive",
  neutral: "text-foreground",
};

function App(): JSX.Element {
  // The module never rejects; a failed read is an "unavailable" snapshot.
  const snapshot = resource(async () => ({
    value: parseSnapshot(await PapTui.snapshot()),
    at: new Date().toLocaleTimeString("en-US", { hour12: false }),
  }));
  const section = signal<Section>("overview");
  const query = signal("");
  let search: InputRef | undefined;

  const refresh = () => {
    if (!snapshot.loading()) snapshot.refetch();
  };
  const timer = setInterval(refresh, REFRESH_MS);
  cleanup(() => clearInterval(timer));

  const unbind = keymap.bind(
    {
      r: refresh,
      q: () => Application.quit(),
      "1": () => section.set("overview"),
      "2": () => section.set("agents"),
      "3": () => section.set("models"),
      "/": () => {
        section.set("models");
        queueMicrotask(() => search?.focus());
      },
    },
    { when: "notEditing" },
  );
  cleanup(unbind);

  return (
    <View class="flex-1 bg-background">
      <View class="flex-row items-center gap-2 px-2">
        <Text class="font-bold text-foreground">Private AI Proxy</Text>
        <View class="flex-1" />
        <Tabs class="flex-row gap-1">
          {SECTIONS.map((item) => (
            <Tab selected={section() === item.id} onPress={() => section.set(item.id)} class="group px-1">
              <Text class="text-muted-foreground group-selected:text-foreground group-selected:font-bold">
                {`${item.key} ${item.label}`}
              </Text>
            </Tab>
          ))}
        </Tabs>
      </View>
      <View class="flex-1 px-2">
        <If when={snapshot()?.value} else={<Text class="text-muted-foreground">Connecting to the background service…</Text>}>
          {(current) => (
            <If when={connected(current())} else={<Offline snapshot={current()} />}>
              {(status) => (
                <>
                  <If when={section() === "overview"}>
                    <Overview status={status()} />
                  </If>
                  <If when={section() === "agents"}>
                    <Agents status={status()} />
                  </If>
                  <If when={section() === "models"}>
                    <Models
                      status={status()}
                      query={query()}
                      onQuery={(value) => query.set(value)}
                      inputRef={(ref) => (search = ref)}
                    />
                  </If>
                </>
              )}
            </If>
          )}
        </If>
      </View>
      <View class="flex-row gap-2 px-2">
        <Text class="flex-1 text-muted-foreground line-clamp-1">
          r refresh · 1-3 sections · / search models · q quit
        </Text>
        <If when={snapshot()?.at}>
          {(at) => <Text class="text-muted-foreground">{`Updated ${at()}`}</Text>}
        </If>
      </View>
    </View>
  );
}

function connected(snapshot: Snapshot): Status | undefined {
  return snapshot.service === "connected" ? snapshot : undefined;
}

function Offline(props: { snapshot: Snapshot }): JSX.Element {
  return (
    <View class="gap-1">
      <Text class="font-bold text-destructive">
        {props.snapshot.service === "offline" ? "Background service is not running" : "Background service unavailable"}
      </Text>
      <Text class="text-muted-foreground">
        {props.snapshot.service === "offline"
          ? "Start it with pap service start, then press r."
          : "It may be another Private AI Proxy version. Run pap status for details, then press r."}
      </Text>
    </View>
  );
}

function Row(props: { label: string; children: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row gap-2">
      <Text class="w-[96px] text-muted-foreground">{props.label}</Text>
      <View class="min-w-0 flex-1 flex-row gap-2">{props.children}</View>
    </View>
  );
}

function Overview(props: { status: Status }): JSX.Element {
  const protection = () => props.status.protection;
  const profile = () => props.status.profile;
  const usage = () => props.status.usage;
  return (
    <Scroll class="flex-1">
      <View class="gap-1">
        <Row label="Protection">
          <Text class={`font-bold ${TONE_CLASS[protection().tone]}`}>{protection().title}</Text>
          <Text class="text-muted-foreground">{formatSince(protection().protectedSince)}</Text>
        </Row>
        <Row label="Profile">
          <If when={profile()} else={<Text class="text-muted-foreground">{"No profile. Sign in with pap profiles login <id>."}</Text>}>
            {(current) => (
              <>
                <Text class="text-foreground line-clamp-1">{`${current().name} · ${current().provider}`}</Text>
                <Text class="text-muted-foreground line-clamp-1">{current().serviceHost}</Text>
                <Text class={current().credentialSaved ? "text-muted-foreground" : "text-yellow-600"}>
                  {current().credentialSaved ? "credential saved" : "no credential"}
                </Text>
              </>
            )}
          </If>
        </Row>
        <Row label="Local API">
          <Text class={`${props.status.endpoint.available ? "text-foreground" : "text-muted-foreground"} line-clamp-1`}>
            {props.status.endpoint.localUrl ?? "Unavailable"}
          </Text>
        </Row>
        <Row label="Session">
          <Text class="text-foreground">{`${formatCount(usage().requests)} requests`}</Text>
          <Text class="text-muted-foreground">
            {`${formatCount(usage().inputTokens)} in · ${formatCount(usage().outputTokens)} out · ${formatCost(usage().costUsd)}`}
          </Text>
        </Row>
        <Row label="Proofs">
          <Text class="text-foreground">{`${formatCount(usage().protected)} verified`}</Text>
          <Text class={usage().blockedLocally > 0 ? "text-yellow-600" : "text-muted-foreground"}>
            {`${formatCount(usage().blockedLocally)} blocked`}
          </Text>
          <Text class={usage().failedProof > 0 ? "text-destructive" : "text-muted-foreground"}>
            {`${formatCount(usage().failedProof)} failed`}
          </Text>
        </Row>
      </View>
    </Scroll>
  );
}

function Agents(props: { status: Status }): JSX.Element {
  return (
    <If
      when={props.status.agents}
      else={<Text class="text-muted-foreground">Agents could not be read. Press r to retry.</Text>}
    >
      {(agents) => (
        <If when={agents().length > 0} else={<Text class="text-muted-foreground">No supported agents found.</Text>}>
          <>
            <If when={agents().some((agent) => agent.needsAttention)}>
              <Text class="text-muted-foreground">Run pap agents list for details.</Text>
            </If>
            <Scroll class="flex-1">
              <View>
                <Each of={agents()} key={(agent) => agent.id}>
                  {(agent) => (
                    <View class="flex-row gap-2" focusable>
                      <Text class="flex-1 text-foreground line-clamp-1">{agent().name}</Text>
                      <Text class={TONE_CLASS[agentState(agent()).tone]}>{agentState(agent()).label}</Text>
                    </View>
                  )}
                </Each>
              </View>
            </Scroll>
          </>
        </If>
      )}
    </If>
  );
}

function Models(props: {
  status: Status;
  query: string;
  onQuery: (value: string) => void;
  inputRef: (ref: InputRef) => void;
}): JSX.Element {
  const shown = () => filterModels(props.status.models, props.query);
  return (
    <View class="flex-1 gap-1">
      <Input
        ref={props.inputRef}
        value={props.query}
        onChange={({ value }) => props.onQuery(value)}
        placeholder="Search models"
        class="w-full"
      />
      <If
        when={props.status.models.length > 0}
        else={<Text class="text-muted-foreground">No models yet. Models appear after the service is verified.</Text>}
      >
        <If when={shown().length > 0} else={<Text class="text-muted-foreground">No models match.</Text>}>
          <Scroll class="flex-1">
            <View>
              <Each of={shown()} key={(model) => model.id}>
                {(model) => (
                  <View class="flex-row gap-2" focusable>
                    <Text class="min-w-0 flex-1 text-foreground line-clamp-1">{model().id}</Text>
                    <Text class="text-muted-foreground">{model().kind}</Text>
                    <Text class="w-[64px] text-muted-foreground">{formatContext(model().contextLength)}</Text>
                    <Text class={model().tee ? "w-[32px] text-green-600" : "w-[32px] text-muted-foreground"}>
                      {model().tee ? "TEE" : ""}
                    </Text>
                  </View>
                )}
              </Each>
            </View>
          </Scroll>
        </If>
      </If>
      <Text class="text-muted-foreground">{`${shown().length} of ${props.status.models.length} models`}</Text>
    </View>
  );
}

mount(() => <App />);
