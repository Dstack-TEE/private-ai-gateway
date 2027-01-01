// An OHTTP E2EE relay that holds the API key (spec/ohttp-e2ee.md §5). Users
// seal requests with createOhttpFetch({ relay: { origin, holdsApiKey: true } })
// and their relay token as the API key. The relay sees each inference
// request's model, endpoint, and usage, never its content.
//
//   GATEWAY_URL=https://api.example.com MEASUREMENTS=<reviewed measurements.json>,... \
//   RELAY_API_KEY=... RELAY_USERS=<token>,... node ohttp-relay.mjs
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { pathToFileURL } from 'node:url';

/** A Node request handler. `users` maps relay tokens to user names. */
// `upstream` should be a verified fetch, such as `connectAci(...).fetch`.
export function createRelay({ gateway, apiKey, users, upstream = fetch, onUsage = console.log }) {
  const target = new URL('/.well-known/ohttp-gateway', gateway).href;
  return async (req, res) => {
    try {
      // Key configurations pass through.
      if (req.method === 'GET') return await pipe(res, await upstream(target));
      const headers = { 'content-type': req.headers['content-type'], incremental: '?1' };
      const model = req.headers['e2ee-model'];
      const path = req.headers['e2ee-path'];
      let bill;
      // Inference requests carry both relay headers, and the relay pays for them.
      if (model !== undefined || path !== undefined) {
        if (model === undefined || path === undefined) return res.writeHead(400).end();
        const user = users.get(req.headers.authorization?.replace(/^Bearer /i, ''));
        if (user === undefined) return res.writeHead(401).end();
        Object.assign(headers, { authorization: `Bearer ${apiKey}`, 'e2ee-model': model, 'e2ee-path': path });
        bill = { user, model, path, usage: undefined, error: undefined, final: false };
      }
      // The sealed body is forwarded unchanged.
      const body = Buffer.concat(await req.toArray());
      // The latest usage is what the service bills. A stream without `final` has
      // failed, and a request whose upstream call failed may still have run.
      await upstream(target, { method: 'POST', headers, body })
        .then((response) => pipe(res, response, bill))
        .finally(() => bill && onUsage(bill));
    } catch {
      if (res.headersSent) res.destroy();
      else res.writeHead(502).end();
    }
  };
}

/** Stream the gateway's answer on unchanged, reading the §5.2 events into `bill`. */
async function pipe(res, response, bill) {
  res.writeHead(response.status, { 'content-type': response.headers.get('content-type') ?? '' });
  const decoder = new TextDecoder();
  let text = '';
  for await (const chunk of response.body ?? []) {
    res.write(chunk);
    if (!bill) continue;
    const lines = (text += decoder.decode(chunk, { stream: true })).split('\n');
    text = lines.pop();
    for (const line of lines.filter((l) => l.startsWith('data:'))) {
      const event = JSON.parse(line.slice(5));
      Object.assign(bill, { usage: event.usage ?? bill.usage, error: event.error ?? bill.error, final: bill.final || event.final === true });
    }
  }
  res.end();
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { connectAci } = await import('@phala/aci-verifier/node');
  const { GATEWAY_URL, MEASUREMENTS, RELAY_API_KEY, RELAY_USERS, PORT = '8080' } = process.env;
  // The status and usage the relay bills from arrive outside the seal, so it
  // verifies the gateway and pins its TLS key (§5.2). Serving constraints and
  // receipts travel inside the seal.
  const aci = await connectAci({
    baseURL: GATEWAY_URL,
    policy: { acceptedReleases: MEASUREMENTS.split(',').map((path) => JSON.parse(readFileSync(path, 'utf8'))) },
    serving: { requireVerified: false, requireReceipt: false },
  });
  const users = new Map(RELAY_USERS.split(',').map((token, i) => [token, `user-${i + 1}`]));
  createServer(createRelay({ gateway: GATEWAY_URL, apiKey: RELAY_API_KEY, users, upstream: aci.fetch })).listen(Number(PORT));
}
