import { StatusDot } from "./state-label";
import { Button } from "./ui/button";
import { DoneFooter } from "./app-dialog";
import { Dialog, DialogClose, DialogContent, DialogFooter, DialogHeader, DialogTitle, DialogDescription, DialogTrigger } from "./ui/dialog";

export function AgentAttention({ name, message, authorized, action, onRepair }: {
  name: string;
  message: string;
  authorized: boolean;
  action?: "reconnect" | "disconnect";
  onRepair(): void;
}) {
  const label = authorized ? "Check model" : action === "reconnect" ? "Reconnect required" : action === "disconnect" ? "Finish disconnecting" : "Check configuration";
  return <Dialog>
    <DialogTrigger render={<Button variant="outline" size="xs" />} aria-label={`${name}: ${label}`}>
      <StatusDot tone="warning" />{label}
    </DialogTrigger>
    {/* The chrome of `AppDialog`: no close button, and a footer that ends it. */}
    <DialogContent showCloseButton={false}>
      <DialogHeader><DialogTitle>{name}: {label}</DialogTitle><DialogDescription className="break-words">{message}</DialogDescription></DialogHeader>
      {action
        ? <DialogFooter>
          <DialogClose render={<Button variant="outline" />}>Cancel</DialogClose>
          <DialogClose render={<Button />} onClick={onRepair}>{action === "reconnect" ? "Reconnect" : "Disconnect"} {name}</DialogClose>
        </DialogFooter>
        : <DoneFooter />}
    </DialogContent>
  </Dialog>;
}
