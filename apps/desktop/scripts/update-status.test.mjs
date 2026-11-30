import assert from "node:assert/strict";
import { test } from "node:test";
import { activityLabel, offersRestart } from "../src/renderer/lib/update-status.ts";

test("Restart to Update stays clickable while a check or download runs", () => {
  assert.equal(offersRestart(true, undefined), true);
  assert.equal(offersRestart(true, "checking"), true);
  assert.equal(activityLabel("checking", 42), "Downloading… 42%");
});

test("Restart to Update gives way to status text only for a channel change or the installation", () => {
  assert.equal(offersRestart(false, undefined), false);
  assert.equal(offersRestart(true, "changing"), false);
  assert.equal(offersRestart(true, "restarting"), false);
  assert.equal(activityLabel("restarting", undefined), "Restarting to update…");
});
