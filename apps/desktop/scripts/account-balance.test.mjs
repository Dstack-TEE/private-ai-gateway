import assert from "node:assert/strict";
import { test } from "node:test";
import { QueryCache, QueryClient } from "@tanstack/react-query";
import { accountBalanceQuery, loginSaveBilling } from "../src/renderer/lib/account-balance.ts";

test("key usage failures keep the last value and do not opt in to balance alerts", async (t) => {
  const alertTitles = [];
  const client = new QueryClient({
    queryCache: new QueryCache({
      onError: (_error, query) => {
        if (query.meta?.errorTitle) alertTitles.push(query.meta.errorTitle);
      },
    }),
  });
  t.after(() => client.clear());

  const unavailable = new Error("Usage unavailable");
  const balance = { canTopUp: false, scope: {}, usedPercent: 20, subscriptionInactive: false };
  let response = unavailable;
  const fetchBalance = async () => {
    if (response instanceof Error) throw response;
    return response;
  };
  const identity = { provider: "redpill", target: { kind: "profile", profileId: "profile" } };
  const keyQuery = accountBalanceQuery({ ...identity, gatewayUrl: "https://gateway.example" }, fetchBalance);

  await assert.rejects(client.fetchQuery(keyQuery), unavailable);
  assert.equal(client.getQueryData(keyQuery.queryKey), undefined);

  response = balance;
  await client.fetchQuery(keyQuery);
  response = unavailable;
  await assert.rejects(client.fetchQuery({ ...keyQuery, staleTime: 0 }), unavailable);
  assert.deepEqual(client.getQueryData(keyQuery.queryKey), balance);
  assert.deepEqual(alertTitles, []);

  const oauthQuery = accountBalanceQuery(identity, fetchBalance);
  await assert.rejects(client.fetchQuery(oauthQuery), unavailable);
  assert.deepEqual(alertTitles, ["Could not read the account balance"]);

  response = null;
  await client.fetchQuery(keyQuery);
  assert.equal(client.getQueryData(keyQuery.queryKey), null);
});

test("a sign-in save sends a billing choice only for RedPill", () => {
  // Phala shows the billing its approval page chose; Save and Retry never send it back.
  for (const funding of ["credits", "subscription", undefined]) {
    assert.deepEqual(loginSaveBilling("phala", funding, true), { funding: undefined, overflowToCredits: undefined });
  }
  assert.deepEqual(loginSaveBilling("redpill", "subscription", undefined), { funding: "subscription", overflowToCredits: false });
  assert.deepEqual(loginSaveBilling("redpill", "subscription", true), { funding: "subscription", overflowToCredits: true });
  assert.deepEqual(loginSaveBilling("redpill", "credits", true), { funding: "credits", overflowToCredits: undefined });
  assert.deepEqual(loginSaveBilling("redpill", undefined, undefined), { funding: undefined, overflowToCredits: undefined });
});
