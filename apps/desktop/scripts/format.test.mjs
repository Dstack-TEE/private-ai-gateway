import assert from "node:assert/strict";
import { test } from "node:test";
import { countOf, currency, formatCompact } from "../src/renderer/lib/format.ts";

test("a count of one takes the singular, any other count the plural", () => {
  assert.equal(countOf(1, "record", "records"), "1 record");
  assert.equal(countOf(0, "record", "records"), "0 records");
  assert.equal(countOf(2, "duplicate", "duplicates"), "2 duplicates");
});

test("a compact figure keeps small fractions, as on the cost axis", () => {
  assert.equal(formatCompact(0.02), "0.02");
  assert.equal(formatCompact(0.25), "0.25");
  assert.equal(formatCompact(1500), "1.5K");
});

test("a cost is exact to six decimals and shows at least two, as the CLI writes it", () => {
  assert.equal(currency(0), "$0.00");
  assert.equal(currency(0.4), "$0.40");
  assert.equal(currency(0.0125), "$0.0125");
  assert.equal(currency(0.000035), "$0.000035");
  assert.equal(currency(0.0000004), "$0.00");
  assert.equal(currency(12.5), "$12.50");
});
