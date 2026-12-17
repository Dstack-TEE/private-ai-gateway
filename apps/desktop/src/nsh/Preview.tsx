import { colorScheme, mount, Scroll, setColorScheme, signal, Text, View } from "nsh";
import type { ModelSummary } from "../shared/contracts";
import { ModelTable } from "./pages/ModelTable";
import { modelColumns } from "./pages/models";
import { applyPlatformTheme, currentPlatform, type AppearancePlatform } from "./ui/platform-theme";
import { Window } from "nsh/desktop";
import {
  Badge, Button, Card, CardHeader, Detail, Divider, Empty, Field, IconButton, icons, Label,
  Muted, Section, Segmented, Select, Sheet, StateLabel, Stat, Switch, Value,
} from "./ui";

const example: ModelSummary = {
  id: "example/chat", name: "Example", kind: "chat", inputModalities: ["text"],
  outputModalities: ["text"], capabilities: [], inputPricePerMillion: 1, outputPricePerMillion: 2,
};

// Separate NSH entry point. All interactions are local to this preview.
function Preview() {
  const target = signal<AppearancePlatform>(currentPlatform);
  applyPlatformTheme(currentPlatform);
  const name = signal("Personal");
  const provider = signal("redpill");
  const enabled = signal(true);
  const dialog = signal(false);
  const copied = signal("");
  const modelOpen = signal(false);
  const open = () => dialog.set(true);
  const reset = () => {
    name.set("Personal");
    provider.set("redpill");
    enabled.set(true);
  };
  return (
    <Scroll class="flex-1 bg-background">
      <View class="mx-auto w-full max-w-3xl gap-4 p-4">
        <View class="flex-row flex-wrap items-center justify-between gap-3">
          <Text role="header" class="text-(length:--text-title) font-semibold text-foreground">PAP components</Text>
          <Segmented label="Appearance" value={colorScheme()} onChange={setColorScheme} options={[
            { value: "light", label: "Light", icon: icons.sun },
            { value: "dark", label: "Dark", icon: icons.moon },
          ]} />
        </View>
        <Segmented<AppearancePlatform> label="Platform" value={target()} options={[
          { value: "web", label: "Web" }, { value: "macos", label: "macOS" },
          { value: "windows", label: "Windows" }, { value: "linux", label: "Linux" },
        ]} onChange={(next) => {
          applyPlatformTheme(next);
          target.set(next);
        }} />
        <Card>
          <CardHeader title="Actions" action={<IconButton label="Open settings" icon={icons.settings} onPress={open} />} />
          <View class="flex-row flex-wrap items-center gap-2">
            <Button label="Open dialog" icon={icons.plus} variant="primary" size="md" onPress={open} />
            <Button label="Reset" onPress={reset} />
            <Button label="Clear" variant="danger" onPress={() => name.set("")} />
            <Button label="Edit" variant="ghost" onPress={open} />
            <Button label="Details" variant="link" size="xs" onPress={open} />
          </View>
          <View class="flex-row flex-wrap items-center gap-2">
            <Button label="Disabled" disabled onPress={open} />
            <Button label="Saving…" variant="primary" loading onPress={open} />
          </View>
        </Card>
        <Card>
          <CardHeader title="Connection" action={<Switch label="Enable connection" checked={enabled()} onToggle={enabled.set} />} />
          <Field label="Profile name" value={name()} onChange={name.set} placeholder="Enter a name" />
          <Select label="Provider" value={provider()} options={[
            { value: "redpill", label: "RedPill" }, { value: "phala", label: "Phala" }, { value: "custom", label: "Custom" },
          ]} onChange={provider.set} />
          <Divider />
          <View class="flex-row items-center justify-between gap-2">
            <Label text="Managed by policy" />
            <Switch label="Managed by policy" disabled checked={false} onToggle={enabled.set} />
          </View>
        </Card>
        <Card>
          <CardHeader title="Status" adornment={<Badge text="TEE" />} />
          <View class="flex-row flex-wrap gap-2">
            <StateLabel tone="success" text="Protected" />
            <StateLabel tone="neutral" text="Inactive" />
            <StateLabel tone="warning" text="Needs attention" />
            <StateLabel tone="danger" text="Error" />
          </View>
          <Stat label="Requests" value="1,024" detail="Current session" />
        </Card>
        <View class="@container/models">
          <Section title="Models">
            <ModelTable label="Chat models" models={[example]} columns={modelColumns("chat", [example])}
              isCopied={(id) => copied() === id} onCopy={copied.set} onOpen={() => modelOpen.set(true)} />
          </Section>
          <If when={copied()}><Muted text={"Selected for copy: " + copied()} /></If>
          <If when={modelOpen()}>
            <Sheet open title="Model details" onClose={() => modelOpen.set(false)}><Value mono text={example.id} /></Sheet>
          </If>
        </View>
        <Section title="Recent usage"><Empty text="No requests in this session yet." /></Section>
      </View>
      <If when={dialog()}>
        <Sheet open title="Connection details" onClose={() => dialog.set(false)}>
          <View class="gap-3">
            <Detail term="Profile"><Value text={name() || "Unnamed"} /></Detail>
            <Detail term="Provider"><Value mono text={provider()} /></Detail>
            <Muted text={enabled() ? "Connection enabled" : "Connection disabled"} />
          </View>
        </Sheet>
      </If>
    </Scroll>
  );
}

mount(() => <Window id="main">{Preview}</Window>);
