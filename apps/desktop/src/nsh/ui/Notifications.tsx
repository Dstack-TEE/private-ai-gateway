import { cleanup, effect, Overlay, safeArea, Scroll, signal, Text } from "nsh";
import { Toast, ToastStack } from "nsh/base";
import { IconButton } from "./Button";
import { toneColor } from "./Display";
import { Icon } from "./Icon";
import { icons } from "./icons";

const marks = { success: icons.check, danger: icons.triangleAlert, neutral: icons.info };
type NoticeTone = keyof typeof marks;
const notice = signal<{ message: string; tone: NoticeTone } | undefined>(undefined);
const sheetOpen = signal(false);

export function notify(message: string, tone: NoticeTone = "success") {
  notice.set(message ? { message, tone } : undefined);
}

// NSH overlays belong to their window or dialog. Keep one interactive toast
// in the active root so a modal backdrop never covers its dismiss button.
export function Notifications(props: { inSheet?: boolean }) {
  if (props.inSheet) {
    sheetOpen.set(true);
    cleanup(() => sheetOpen.set(false));
  }
  const expanded = signal(false);
  const dismiss = () => notify("");
  const current = () => sheetOpen() === Boolean(props.inSheet) ? notice() : undefined;
  effect(() => {
    if (current()?.tone !== "success" || expanded()) return;
    const timer = setTimeout(dismiss, 4000);
    return () => clearTimeout(timer);
  });
  return (
    <Overlay class="inset-x-0 bottom-0 items-end px-4" style={{ pointerEvents: "box-none", paddingBottom: safeArea().bottom + 16 }}>
      <ToastStack class="w-80 max-w-full" placement="bottomRight" closeOnEscape={false} onExpandedChange={({ expanded: open }) => expanded.set(open)}>
        <If when={current()}>
          {(item) => (
            <Toast transitionStatus="present" role={item().tone === "danger" ? "alert" : "status"}
              accessibilityLabel={item().message} onDismissRequest={dismiss}
              class="flex-row items-center gap-2 rounded-xl border border-border bg-popover py-2 pl-4 pr-2 shadow-lg">
              <Icon source={marks[item().tone]} color={toneColor(item().tone)} />
              <Scroll class="min-w-0 flex-1 max-h-40">
                <Text class="text-sm text-foreground">{item().message}</Text>
              </Scroll>
              <IconButton ghost size="sm" icon={icons.x} label="Dismiss" onPress={dismiss} />
            </Toast>
          )}
        </If>
      </ToastStack>
    </Overlay>
  );
}
