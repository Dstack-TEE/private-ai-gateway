import assert from "node:assert/strict";
import { test } from "node:test";
import { detailWithoutWarning } from "../src/renderer/lib/protection.ts";

const warning = "TCB status OutOfDate requires attention, advisories INTEL-SA-00837, INTEL-SA-01079";

test("the sentence that repeats a warning leaves the detail, and the rest stays as written", () => {
  assert.equal(
    detailWithoutWarning(`WARNING: ${warning}. tdx quote verified and binds report_data. Collateral from https://pccs.phala.network`, warning),
    "tdx quote verified and binds report_data. Collateral from https://pccs.phala.network",
  );
});

test("a detail without the warning is unchanged", () => {
  const detail = "TCB status UpToDate. tdx quote verified and binds report_data. Collateral from https://pccs.phala.network/sgx/v4";
  assert.equal(detailWithoutWarning(detail, warning), detail);
});
