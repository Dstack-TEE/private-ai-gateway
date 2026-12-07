import assert from "node:assert/strict";

// Repetition is diagnostic context, never evidence of an upstream failure.
export function repeatedOutput(text) {
  let longest;
  for (const [run, character] of text.matchAll(/(\S)\1{499,}/gu)) {
    const length = run.length / character.length;
    if (!longest || length > longest.length) longest = { character, length };
  }
  return longest;
}

// Usage pages are newest first; IDs exclude older requests even within one second.
export const latestReplyUsage = (records, previousIds) => records.find(({ id }) => !previousIds.has(id));

// Client-cancelled streams have no complete response receipt to verify.
export function newUsageForVerification(records, previousIds) {
  return records.filter(({ id, responseInterruption }) =>
    !previousIds.has(id) && responseInterruption !== "clientCancelled");
}

export function assertVerifiedUsage(records, subject) {
  assert.ok(records.length > 0, `${subject} has no usage record`);
  if (records.some(({ status, verified }) => status !== 200 || verified !== true)) {
    const details = records.map(({ path, status, verified, detail }) =>
      `${path}: HTTP ${status}, verified ${verified}: ${detail}`);
    assert.fail(`${subject} did not verify\n${details.join("\n")}`);
  }
}

export function classifyReplyFailure({ error, status, signal, record, model, reply, timeout }) {
  if (error?.code === "ETIMEDOUT") {
    return record?.leftDevice === true && record.status === 200 && record.verified === null
      ? { upstream: true, reason: `upstream model did not finish its response (stream still open after ${timeout / 1000} s), model ${model}` }
      : { upstream: false, reason: `timed out after ${timeout / 1000} s` };
  }
  return {
    upstream: false,
    reason: error ? `did not finish: ${error.message}` : `exited ${status ?? signal} without replying ${reply}`,
  };
}
