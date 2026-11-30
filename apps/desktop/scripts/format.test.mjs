import assert from "node:assert/strict";
import { test } from "node:test";
import { countOf } from "../src/renderer/lib/format.ts";

test("a count of one takes the singular, any other count the plural", () => {
  assert.equal(countOf(1, "record", "records"), "1 record");
  assert.equal(countOf(0, "record", "records"), "0 records");
  assert.equal(countOf(2, "duplicate", "duplicates"), "2 duplicates");
});
