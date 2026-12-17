import { Scroll, Text, View, type JSX } from "nsh";
import { Dialog } from "nsh/base";
import { Button, IconButton } from "./Button";
import { icons } from "./icons";

/** A modal sheet with a title, a scrolling body and a Done button. */
export function Sheet(props: { open: boolean; title: string; description?: string; onClose: () => void; children?: JSX.Element }): JSX.Element {
  return (
    <Dialog
      open={props.open}
      presentation="formSheet"
      accessibilityLabel={props.title}
      onOpenChange={({ open }) => { if (!open) props.onClose(); }}
      class="m-auto h-[85%] max-h-[700px] w-[94%] max-w-xl rounded-(--radius-dialog) bg-card shadow-md"
      backdropClass="bg-neutral-950/40"
    >
      <View class="flex-1 gap-4 p-6">
        <View class="gap-1">
          <View class="flex-row items-center justify-between gap-2">
            <Text role="header" class="min-w-0 flex-1 text-base font-medium text-foreground">{props.title}</Text>
            <IconButton ghost size="sm" label="Close" icon={icons.x} onPress={props.onClose} />
          </View>
          <If when={props.description}>
            <Text class="text-sm text-muted-foreground">{props.description}</Text>
          </If>
        </View>
        <Scroll class="min-h-0 flex-1">{props.children}</Scroll>
        <View class="flex-row justify-end">
          <Button label="Done" onPress={props.onClose} />
        </View>
      </View>
    </Dialog>
  );
}
