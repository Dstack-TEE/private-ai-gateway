import { AlertDialog } from "nsh/base";
import { createDialogQueue } from "../shared/lib/dialog-queue";
import { report } from "./session";

interface Question {
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel?: string;
  destructive?: boolean;
}

// A late answer after sign-out belongs to the old workspace.
let active: Question | undefined;
const queue = createDialogQueue<Question>((question) => {
  active = question;
  void present(question);
}, () => { active = undefined; });

async function present(question: Question) {
  let confirmed = false;
  try {
    const { action } = await AlertDialog.show({
      title: question.title,
      description: question.message,
      actions: [
        { label: question.cancelLabel ?? "Cancel", role: "cancel", id: "cancel" },
        { label: question.confirmLabel, role: question.destructive ? "destructive" : undefined, id: "confirm" },
      ],
    });
    confirmed = action === "confirm";
  } catch (error) {
    if (active === question) report(error);
  }
  if (active !== question) return;
  queue.answer(confirmed);
  queue.closed();
}

export const ask = queue.ask;
export const cancelConfirmations = queue.cancelAll;
