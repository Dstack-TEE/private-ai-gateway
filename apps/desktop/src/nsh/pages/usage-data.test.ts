import { expect, test } from "nsh/test";
import { modelChartData } from "./usage-data";

test("usage keeps requests grouped on a neighboring day in the service time zone", () => {
  const point = { day: "2026-03-02", requests: 1, inputTokens: 6, outputTokens: 4, tokens: 10, costUsd: 0.7 };
  const day = new Date(2026, 2, 1);
  const chart = modelChartData({
    series: [point], modelSeries: [{ ...point, model: "example" }], models: ["example"],
  }, "cost", { start: day, end: day });
  expect(chart.rows.map((row) => row[chart.series[0].key])).toEqual([0, 0.7]);
});
