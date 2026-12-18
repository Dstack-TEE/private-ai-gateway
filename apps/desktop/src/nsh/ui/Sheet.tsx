import { cleanup, context, Scroll, Text, View, type JSX } from "nsh";
import { Dialog } from "nsh/base";
import { Button, IconButton } from "./Button";
import { icons } from "./icons";

/** A workspace can defer menu commands while a page owns a sheet. */
export const PageSheets = context<(() => () => void) | undefined>(undefined);

/** A modal sheet with a scrolling body and fixed actions. */
export function Sheet(props: { open: boolean; title: string; description?: string; onClose: () => void; footer?: JSX.Element; children?: JSX.Element }): JSX.Element {
  const register = PageSheets();
  if (register) cleanup(register());
  return (
    <Dialog
      open={props.open}
      presentation="formSheet"
      accessibilityLabel={props.title}
      onOpenChange={({ open }) => { if (!open) props.onClose(); }}
      class="m-auto max-h-[88%] w-[94%] max-w-xl shrink overflow-hidden rounded-(--radius-dialog) border border-border bg-card shadow-md"
      backdropClass="bg-neutral-950/40"
    >
      <View class="gap-1 border-b border-border px-4 py-3 md:px-5">
        <View class="flex-row items-center justify-between gap-2">
          <Text role="header" class="min-w-0 flex-1 text-base font-semibold text-foreground">{props.title}</Text>
          <IconButton ghost size="sm" label="Close" icon={icons.x} onPress={props.onClose} />
        </View>
        <If when={props.description}>
          <Text class="text-sm text-muted-foreground">{props.description}</Text>
        </If>
      </View>
      <Scroll class="min-h-0 shrink">
        <View class="px-4 py-4 md:px-5">{props.children}</View>
      </Scroll>
      <View class="flex-row flex-wrap justify-end gap-2 border-t border-border px-4 py-3 md:px-5">
        {props.footer ?? <Button label="Done" onPress={props.onClose} />}
      </View>
    </Dialog>
  );
}
