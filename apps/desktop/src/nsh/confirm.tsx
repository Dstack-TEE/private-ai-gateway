import { cleanup, signal, Text, View, type JSX } from "nsh";
import { createDialogQueue } from "../shared/lib/dialog-queue";
import { Dialog } from "nsh/base";
import { Button } from "./ui";

/** A question the tray, the menu bar or the window asks before a disruptive action. */
export interface Question {
  title: string;
  message: string;
  confirmLabel: string;
  destructive?: boolean;
}

const asking = signal<Question | null>(null);
const queue = createDialogQueue<Question>(asking.set, () => asking.set(null));
export const ask = queue.ask;

/** The app-wide confirmation, a modal alert over whatever page shows. */
export function Confirmation(): JSX.Element {
  cleanup(queue.cancelAll);
  return (
    <Dialog
      open={asking() !== null}
      accessibilityLabel={asking()?.title ?? ""}
      onOpenChange={({ open }) => { if (!open) queue.answer(false); }}
      onClose={queue.closed}
      class="m-auto w-[94%] max-w-md rounded-(--radius-dialog) bg-card shadow-md"
      backdropClass="bg-neutral-950/40"
    >
      <View role="alert" class="gap-4 p-6">
        <View class="gap-1.5">
          <Text role="header" class="text-base font-medium text-foreground">{asking()?.title ?? ""}</Text>
          <Text class="text-sm text-muted-foreground">{asking()?.message ?? ""}</Text>
        </View>
        <View class="flex-row flex-wrap justify-end gap-2">
          <Button label="Cancel" onPress={() => queue.answer(false)} />
          <Button label={asking()?.confirmLabel ?? "Continue"} variant={asking()?.destructive ? "danger" : "primary"} onPress={() => queue.answer(true)} />
        </View>
      </View>
    </Dialog>
  );
}
