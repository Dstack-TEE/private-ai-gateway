import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: import.meta.dirname,
  updateSnapshots: "none",
  workers: 1,
  outputDir: "../../.nsh/ui-test-results",
  snapshotPathTemplate: "{testDir}/screenshots/{arg}{ext}",
  use: { reducedMotion: "reduce", viewport: { width: 800, height: 1080 } },
});
