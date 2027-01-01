import { expect, open, test } from "nsh/test";

test("opening a sheet again reads the latest switch value", async () => {
  const app = await open("./Preview.tsx", { width: 1052, height: 844 });
  await app.press("Open dialog");
  expect(app.texts()).toContain("Connection enabled");
  await app.press("Done");
  await app.press("Enable connection");
  await app.press("Open dialog");
  expect(app.texts()).toContain("Connection disabled");
  await app.press("Close");
  expect(app.texts()).not.toContain("Connection details");
});
