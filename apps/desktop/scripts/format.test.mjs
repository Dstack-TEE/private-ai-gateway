import assert from "node:assert/strict";
import { test } from "node:test";
import { countOf, currency, formatCalendarDate, formatCompact, formatMoney, formatUsageValue } from "../src/renderer/lib/format.ts";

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
  assert.equal(currency(5e-7), "$0.000001");
  assert.equal(currency(1234.5), "$1,234.50");
  assert.equal(currency(-1.5), "-$1.50");
});

test("a balance or total shows cents from $1, and four significant digits below it", () => {
  assert.equal(formatMoney(14022.579542), "$14,022.58");
  assert.equal(formatMoney(1.23456), "$1.23");
  assert.equal(formatMoney(0.2146123), "$0.2146");
  assert.equal(formatMoney(0.000123), "$0.000123");
  assert.equal(formatMoney(0.0125), "$0.0125");
  assert.equal(formatMoney(0.999), "$0.999");
  assert.equal(formatMoney(0.99996), "$1.00");
  assert.equal(formatMoney(0.5), "$0.50");
  assert.equal(formatMoney(0.05), "$0.05");
  assert.equal(formatMoney(0), "$0.00");
  assert.equal(formatMoney(-0.2146123), "-$0.2146");
  assert.equal(formatMoney(-1234.5), "-$1,234.50");
});

test("the usage chart writes a cost as the Cost card does, and a count in full", () => {
  assert.equal(formatUsageValue("cost", 0.2146123), "$0.2146");
  assert.equal(formatUsageValue("cost", 14022.579542), "$14,022.58");
  assert.equal(formatUsageValue("tokens", 1234567), "1,234,567");
  assert.equal(formatUsageValue("requests", 12), "12");
});

test("a deprecation date is the UTC calendar date, whatever the local time zone", () => {
  assert.equal(formatCalendarDate(Date.UTC(2026, 10, 20)), "Nov 20, 2026");
});
