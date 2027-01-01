import { expect, test } from "nsh/test";
import { formatUsageSearch, parseUsageSearch } from "./usage-search";

test("usage search round-trips and validates", () => {
  expect(parseUsageSearch("?agent=codex&range=30d&rows=50")).toEqual({ agent: "codex", model: "", range: { preset: "30d" }, rows: 50 });
  // TanStack's JSON values: a numeric-looking id is quoted, rows is a number.
  expect(parseUsageSearch("?agent=%22123%22&rows=%2250%22").agent).toBe("123");
  expect(parseUsageSearch("?agent=%22123%22&rows=%2250%22").rows).toBe(20);
  expect(parseUsageSearch("?agent=123").agent).toBe("123");
  // Invalid values fall back; a custom range needs two real days in order.
  expect(parseUsageSearch("?range=1y&rows=7&from=2026-02-30&to=2026-03-01")).toEqual({ agent: "", model: "", range: { preset: "7d" }, rows: 20 });
  expect(parseUsageSearch("?from=2026-03-02&to=2026-03-01").range).toEqual({ preset: "7d" });
  expect(parseUsageSearch("?range=30d&from=2026-03-01&to=2026-03-02").range).toEqual({ preset: "custom", from: "2026-03-01", to: "2026-03-02" });
  expect(formatUsageSearch({ agent: "", model: "", range: { preset: "7d" }, rows: 20 })).toBe("");
  expect(formatUsageSearch({ agent: "123", model: "deepseek/deepseek-v3", range: { preset: "all" }, rows: 100 })).toBe("?agent=%22123%22&model=deepseek%2Fdeepseek-v3&range=all&rows=100");
  const custom = { agent: "codex", model: "", range: { preset: "custom" as const, from: "2026-01-01", to: "2026-01-31" }, rows: 50 as const };
  expect(parseUsageSearch(formatUsageSearch(custom))).toEqual(custom);
});
