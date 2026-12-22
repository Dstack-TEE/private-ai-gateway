import { cleanup, computed, keymap, mount, signal, Scroll, Text, View, type JSX, type ScrollRef } from "nsh";
import { Input } from "nsh/base";
import { exit, type ChildProcess } from "process";
import type { AgentStatus, AppState, UsagePage } from "../src/shared/contracts.generated";
import { actions, sections, type Action, type Field, type Section } from "./actions";
import { command, interactive, message, plain, preview, snapshot, type Snapshot } from "./cli";
import { formatCost, formatCount, formatSince, serviceHost } from "./status";

function Overview(props: { state: AppState }): JSX.Element {
  const state = () => props.state;
  const profile = () => state().profiles.find(item => item.id === state().activeProfileId);
  const usage = () => state().sessionUsage;
  return (
    <View>
      <Text class="font-bold text-foreground">{`${state().protection.title}  ${formatSince(state().protectedSince)}`}</Text>
      <If when={profile()} else={<Text class="text-muted-foreground">No profile · press 4 to sign in or add a key</Text>}>
        {current => <Text class="line-clamp-1">{plain(`${current().name} · ${current().provider} · ${serviceHost(current().remoteUrl)} · ${current().credentialSaved ? "credential saved" : "no credential"}`)}</Text>}
      </If>
      <Text>{`Local API   ${state().endpointError ? "Unavailable" : state().proxyUrl ?? "Unavailable"}`}</Text>
      <Text>{`Session     ${formatCount(usage().requests)} requests · ${formatCount(usage().inputTokens)} in · ${formatCount(usage().outputTokens)} out · ${formatCost(usage().costUsd)}`}</Text>
      <Text>{`Proofs      ${usage().protected} verified · ${usage().blockedLocally} blocked · ${usage().failedProof} failed`}</Text>
    </View>
  );
}

type Screen = "menu" | "form" | "confirm" | "busy" | "result";

function App(): JSX.Element {
  const section = signal<Section>("Home");
  const screen = signal<Screen>("menu");
  const service = signal<Snapshot | undefined>(undefined);
  const state = () => {
    const current = service();
    return current?.service === "connected" ? current.state : undefined;
  };
  const agents = signal<AgentStatus[]>([]);
  const page = signal<UsagePage | undefined>(undefined);
  const filters = signal<string[]>([]);
  const cursor = signal<string | undefined>(undefined);
  const query = signal("");
  const searching = signal(false);
  const submenu = signal<Action | undefined>(undefined);
  const rows = computed(() => submenu()?.children ?? actions(section(), state(), agents(), query(), page(), filters(), cursor()));
  const selected = signal(0);
  const offset = () => Math.max(0, selected() - 8);
  const error = signal("");
  const action = signal<Action>({ label: "" });
  const field = signal<Field | undefined>(undefined);
  const choice = signal(0);
  const options = computed(() => {
    const current = field();
    if (!current?.choices) return [];
    return current.optional ? ["", ...current.choices] : current.choices;
  });
  const input = signal("");
  const output = signal("");
  const failed = signal(false);
  const updated = signal("");
  let parentIndex = 0;
  let step = 0;
  let args: string[] = [];
  let answers: string[] = [];
  let secret: string | undefined;
  let login: ChildProcess | undefined;
  let hide: ReturnType<typeof setTimeout> | undefined;
  let scroll: ScrollRef | undefined;
  let scrollY = 0;
  let generation = 0;
  let refreshing = false;

  async function refresh() {
    if (screen() !== "menu" || submenu() || searching()) return;
    const ticket = ++generation;
    refreshing = true;
    const current = await snapshot();
    if (ticket !== generation) return;
    service.set(current);
    error.set("");
    try {
      if (section() === "Agents") {
        const answer = await command(["--json", "agents", "list"]);
        if (ticket !== generation) return;
        agents.set(JSON.parse(answer));
      } else if (section() === "Usage") {
        const after = cursor();
        const answer = await command(["--json", "usage", "list", ...filters(), ...(after ? ["--cursor", after] : [])]);
        if (ticket !== generation) return;
        page.set(JSON.parse(answer));
      }
    } catch (reason) {
      if (ticket !== generation) return;
      agents.set([]);
      page.set(undefined);
      error.set(message(reason));
    }
    selected.set(Math.min(selected(), rows().length - 1));
    updated.set(new Date().toLocaleTimeString("en-US", { hour12: false }));
    refreshing = false;
  }
  void refresh();
  const timer = setInterval(() => { if (!refreshing) void refresh(); }, 5000);
  cleanup(() => { clearInterval(timer); clearTimeout(hide); });

  function open(sectionName: Section) {
    if (screen() !== "menu") return;
    section.set(sectionName);
    submenu.set(undefined);
    selected.set(0);
    error.set("");
    void refresh();
  }

  function back() {
    if (screen() === "busy") {
      login?.kill();
      return;
    }
    clearTimeout(hide);
    secret = undefined;
    input.set("");
    output.set("");
    error.set("");
    field.set(undefined);
    if (searching()) searching.set(false);
    else if (screen() !== "menu") screen.set("menu");
    else if (submenu()) {
      submenu.set(undefined);
      selected.set(parentIndex);
    } else if (section() === "Models") query.set("");
    void refresh();
  }

  function result(text: string, failure = false) {
    failed.set(failure);
    output.set(plain(text) || (failure ? "Command failed" : "Done"));
    scrollY = 0;
    screen.set("result");
    if (action().reveal || args[1] === "login") hide = setTimeout(back, 20000);
  }

  async function execute() {
    const value = secret;
    secret = undefined;
    const signingIn = args[1] === "login";
    screen.set("busy");
    output.set("Working…");
    try {
      if (action().activeProfile) {
        const latest = await snapshot();
        if (latest.service !== "connected" || latest.state.activeProfileId !== state()?.activeProfileId) {
          throw new Error("The active profile changed or the service disconnected. Refresh and try again.");
        }
      }
      const answer = value !== undefined || signingIn
        ? await interactive(args, value, text => output.set(text), child => { if (signingIn) login = child; })
        : await command(args, !!action().confirm);
      if (action().confirm) {
        submenu.set(undefined);
        selected.set(0);
      }
      result(answer);
    } catch (reason) {
      result(message(reason), true);
    } finally {
      login = undefined;
    }
  }

  async function advance() {
    const item = action();
    const next = item.fields?.[step];
    if (next) {
      choice.set(0);
      field.set(next);
      screen.set("form");
      return;
    }
    if (item.page) {
      if (item.page !== "next") filters.set(args);
      cursor.set(item.page === "next" ? page()?.nextCursor ?? undefined : undefined);
      page.set(undefined);
      screen.set("menu");
      open("Usage");
      return;
    }
    if (!item.confirm) return execute();
    const parent = submenu();
    const context = parent ? [parent.label, parent.detail].filter(Boolean).join(" · ") : "";
    if (item.activeProfile) {
      answers.push("Active profile   " + (state()?.activeProfileId || "None"));
    }
    let review = plain([item.confirm, context, ...answers].filter(Boolean).join("\n"));
    if (item.preview) {
      screen.set("busy");
      output.set("Reading agent configuration…");
      try {
        const change = await preview(args);
        args = change.args;
        review += "\n\n" + change.text;
      } catch (reason) {
        result(message(reason), true);
        return;
      }
    }
    scrollY = 0;
    output.set(review);
    screen.set("confirm");
  }

  function submit(current: Field, text: string) {
    const value = current.secret ? text : text.trim();
    if (!value && !current.optional && !current.allowEmpty) {
      error.set("Enter a valid value.");
      return;
    }
    if ((!current.secret && value.startsWith("-")) || /[\x00-\x1f]/.test(value)) {
      error.set("Use a single value without control characters or a leading dash.");
      return;
    }
    if (current.path && value && !/^(\/|[A-Za-z]:[\\/])/.test(value)) {
      error.set("Enter an absolute path.");
      return;
    }
    if (value || current.allowEmpty) {
      if (!current.secret) answers.push(current.label + "   " + (value || "(clear)"));
      if (current.flag) args.push(current.flag);
      if (current.secret) secret = value;
      else if (current.switchChoice) args.push("--" + value);
      else args.push(value);
    }
    step++;
    input.set("");
    field.set(undefined);
    error.set("");
    queueMicrotask(advance);
  }

  function choose() {
    const current = field();
    if (screen() === "form" && current?.choices) return submit(current, options()[choice()]);
    if (screen() === "result") return back();
    if (screen() !== "menu") return;
    const item = rows()[selected()];
    if (!item) return;
    generation++;
    refreshing = false;
    error.set("");
    if (item.children) {
      parentIndex = selected();
      submenu.set(item);
      selected.set(0);
      return;
    }
    action.set(item);
    args = [...(item.args ?? [])];
    answers = [];
    step = 0;
    void advance();
  }

  function move(by: number) {
    if (screen() === "form") choice.set(Math.max(0, Math.min(options().length - 1, choice() + by)));
    else if (screen() === "menu") selected.set(Math.max(0, Math.min(rows().length - 1, selected() + by)));
    else {
      scrollY = Math.max(0, scrollY + by * 16);
      scroll?.scrollTo({ y: scrollY, animated: false });
    }
  }

  cleanup(keymap.bind("escape", back, { when: "always" }));
  cleanup(keymap.bind({
    ...Object.fromEntries(sections.map((name, i) => [String(i + 1), () => open(name)])),
    up: () => move(-1), down: () => move(1), k: () => move(-1), j: () => move(1),
    pageup: () => move(-8), pagedown: () => move(8), enter: choose,
    y: () => { if (screen() === "confirm") void execute(); },
    n: () => { if (screen() === "confirm") back(); },
    r: () => { if (screen() === "menu") open(section()); },
    q: () => { if (screen() !== "busy") exit(0); },
    "/": () => {
      if (screen() !== "menu") return;
      open("Models");
      searching.set(true);
    },
  }, { when: "notEditing" }));

  const summary = () => {
    const parent = submenu();
    if (parent) return plain(`${parent.label}   ${parent.detail ?? ""}`);
    if (section() === "Models") {
      const total = state()?.catalog?.models.length ?? 0;
      if (!total) return "No models yet. Verify a profile to load the catalog.";
      return `${rows().length - 1} of ${total} models   ${query()}`;
    }
    if (section() === "Usage") {
      const count = page()?.summary;
      return count ? `${count.requests} requests · ${count.protected} verified · ${formatCost(count.costUsd)}   ${filters().join(" ")}` : "Usage history";
    }
    if (section() === "Agents" && !agents().length) return "No supported agents found.";
    return section();
  };
  const hint = () => {
    if (searching()) return "Enter finish search · Esc back";
    switch (screen()) {
      case "form": return field()?.choices ? "↑↓ choose · Enter continue · Esc cancel" : "Enter continue · Esc cancel";
      case "confirm": return "y confirm · n / Esc cancel · ↑↓ scroll";
      case "busy": return args[1] === "login" ? "Esc cancel sign-in" : "Please wait";
      case "result": return "↑↓ scroll · Enter / Esc back";
      case "menu": return "↑↓ move · Enter select · Esc back · / models · r refresh · q quit";
    }
  };

  return (
    <View class="flex-1 bg-background px-2 gap-1">
      <View class="flex-row gap-2">
        {sections.map((name, i) => (
          <Text class={section() === name ? "font-bold text-foreground" : "text-muted-foreground"}>{`${i + 1} ${name}`}</Text>
        ))}
      </View>
      <If when={screen() === "menu"} else={
        <View class="flex-1 gap-1">
          <Text class="font-bold text-foreground">{action().label}</Text>
          <If when={screen() === "form"} else={
            <Scroll class="flex-1" ref={ref => { scroll = ref; }}>
              <Text class={screen() === "result" && failed() ? "text-destructive" : "text-foreground"}>{output()}</Text>
            </Scroll>
          }>
            <If when={field()}>{current => (
              <View class="gap-1">
                <Text>{`${current().label}${current().optional ? " (optional)" : ""}`}</Text>
                <If when={current().choices} else={
                  <Input autoFocus masked={current().secret} placeholder={current().label} value={input()}
                    onChange={e => input.set(e.value)} onSubmit={e => submit(current(), e.text)} class="w-full" />
                }>
                  <Each of={options()}>{(option, index) => (
                    <Text class={choice() === index() ? "bg-accent font-bold" : "text-foreground"}>
                      {(choice() === index() ? "› " : "  ") + (option() || "Use default or keep current")}
                    </Text>
                  )}</Each>
                </If>
              </View>
            )}</If>
          </If>
        </View>
      }>
        <View class="flex-1 gap-1">
          <If when={section() === "Home"} else={<Text class="font-bold text-foreground line-clamp-1">{summary()}</Text>}>
            <Text class="font-bold text-foreground">Private AI Proxy</Text>
            <If when={state()} else={
              <Text class="text-yellow-600">{!service() ? "Connecting…" : service()?.service === "offline"
                ? "Background service is not running" : "Background service unavailable · check private-ai-proxy on PATH"}</Text>
            }>{current => <Overview state={current()} />}</If>
          </If>
          <If when={searching()}>
            <Input autoFocus value={query()} placeholder="Search models" class="w-full"
              onChange={e => { query.set(e.value); selected.set(0); }} onSubmit={() => searching.set(false)} />
          </If>
          <View class="flex-1 overflow-hidden">
            <Each of={rows().slice(offset(), offset() + 14)}>
              {(row, index) => (
                <View class={selected() === offset() + index() ? "flex-row gap-2 bg-accent" : "flex-row gap-2"}>
                  <Text class="flex-1 line-clamp-1 text-foreground">{`${selected() === offset() + index() ? "›" : " "} ${plain(row().label)}`}</Text>
                  <Text class="text-muted-foreground line-clamp-1">{plain(row().detail ?? (row().children ? "›" : ""))}</Text>
                </View>
              )}
            </Each>
          </View>
          <Text class="text-muted-foreground">{`${selected() + 1}/${rows().length}   Updated ${updated()}`}</Text>
        </View>
      </If>
      <If when={error()}><Text class="text-destructive line-clamp-2">{error()}</Text></If>
      <Text class="text-muted-foreground">{hint()}</Text>
    </View>
  );
}

mount(() => <App />);
