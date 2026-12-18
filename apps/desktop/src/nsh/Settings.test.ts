import { expect, test } from "nsh/test";
import { createMenuNavigation } from "./Settings";
import { section, setPanel } from "./session";

test("tray profile commands leave an open editor in place and do not reopen it on dismissal", () => {
  const menu = createMenuNavigation();
  const targets = ["profiles", "profile-setup"] as const;
  for (const panel of targets) {
    for (const target of targets) {
      setPanel(panel);
      menu.request(target);
      expect(section()).toBe(panel);
      setPanel("");
      menu.resume();
      expect(section()).toBe("");
    }
  }
});
