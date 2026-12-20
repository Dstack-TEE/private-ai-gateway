import { cleanup, context, Scroll, Text, View, type JSX } from "nsh";
import { Dialog } from "nsh/base";
import { Button, IconButton } from "./Button";
import { icons } from "./icons";
import { Notifications } from "./Notifications";

/** A workspace can defer menu commands while a page owns a sheet. */
export const PageSheets = context<(() => () => void) | undefined>(undefined);

interface FrameProps {
  open: boolean;
  title: string;
  description?: string;
  mark?: JSX.Element;
  onClose: () => void;
  children?: JSX.Element;
}

/** Keep the same native dialog mounted when a sheet switches between list and editor. */
export function SheetFrame(props: FrameProps): JSX.Element {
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
          {props.mark}
          <Text role="header" class="min-w-0 flex-1 text-base font-semibold text-foreground">{props.title}</Text>
          <IconButton ghost size="sm" label="Close" icon={icons.x} onPress={props.onClose} />
        </View>
        <If when={props.description}>
          <Text class="text-sm text-muted-foreground">{props.description}</Text>
        </If>
      </View>
      {props.children}
      <If when={props.open}><Notifications inSheet /></If>
    </Dialog>
  );
}

export function SheetContent(props: { children?: JSX.Element; footer: JSX.Element }): JSX.Element {
  return <>
    <Scroll class="min-h-0 shrink">
      <View class="px-4 py-4 md:px-5">{props.children}</View>
    </Scroll>
    <View class="flex-row flex-wrap items-center justify-end gap-2 border-t border-border px-4 py-3 md:px-5">
      {props.footer}
    </View>
  </>;
}

export function Sheet(props: FrameProps & { footer?: JSX.Element }): JSX.Element {
  return <SheetFrame open={props.open} title={props.title} description={props.description} mark={props.mark} onClose={props.onClose}>
    <SheetContent footer={props.footer ?? <Button label="Done" onPress={props.onClose} />}>
      {props.children}
    </SheetContent>
  </SheetFrame>;
}
