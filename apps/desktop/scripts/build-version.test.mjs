import assert from "node:assert/strict";
import { test } from "node:test";
import { shouldReload } from "../src/shared/lib/build-version.ts";

function sessionStorage() {
  const items = new Map();
  return () => ({ getItem: (key) => items.get(key) ?? null, setItem: (key, value) => items.set(key, value) });
}

test("a page reloads once for each backend version other than its own", () => {
  const storage = sessionStorage();
  assert.equal(shouldReload("1.0.0", "1.0.0", storage), false);
  assert.equal(shouldReload("1.1.0", "1.0.0", storage), true);
  assert.equal(shouldReload("1.1.0", "1.0.0", storage), false);
  assert.equal(shouldReload("1.1.0", "1.1.0", storage), false);
  assert.equal(shouldReload("1.2.0", "1.1.0", storage), true);
});

test("a page that cannot remember a reload does not start one", () => {
  assert.equal(shouldReload("1.1.0", "1.0.0", () => { throw new Error("blocked"); }), false);
});
