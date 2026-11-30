import assert from "node:assert/strict";
import { test } from "node:test";
import { trackDownload } from "../src/renderer/lib/download-progress.ts";

const follow = (events) => {
  const reports = [];
  const track = trackDownload((percent) => reports.push(percent));
  for (const event of events) track(event);
  return reports;
};
const chunk = (chunkLength) => ({ event: "Progress", data: { chunkLength } });

test("reports each whole percent of a sized download once", () => {
  assert.deepEqual(follow([
    { event: "Started", data: { contentLength: 1000 } },
    chunk(4), chunk(4), chunk(4), chunk(988),
    { event: "Finished" },
  ]), [0, 1, 100]);
});

test("reports an unknown size once", () => {
  assert.deepEqual(follow([
    { event: "Started", data: { contentLength: null } },
    chunk(10), chunk(10),
  ]), [null]);
});
