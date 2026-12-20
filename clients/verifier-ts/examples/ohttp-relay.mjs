// An OHTTP E2EE relay that holds the API key (spec/ohttp-e2ee.md §5). Users
// seal requests with createOhttpFetch({ relay: { origin, holdsApiKey: true } })
// and their relay token as the API key. The relay sees each inference
// request's model, endpoint, and usage, never its content.
//
//   GATEWAY_URL=https://api.example.com RELAY_API_KEY=... RELAY_USERS=<token>,... node ohttp-relay.mjs
//
// The usage it bills arrives outside the seal, so a production relay verifies
// the gateway and pins its TLS key (ACI §9.1): pass connectAci(...).fetch from
// @phala/aci-verifier/node as `upstream`.
import { createServer } from 'node:http';
import { pathToFileURL } from 'node:url';

/** A Node request handler. `users` maps relay tokens to user names. */
export function createRelay({ gateway, apiKey, users, upstream = fetch, onUsage = console.log }) {
  const target = new URL('/.well-known/ohttp-gateway', gateway).href;
  return async (req, res) => {
    // Key configurations pass through.
    if (req.method === 'GET') return pipe(res, await upstream(target));
    const headers = { 'content-type': req.headers['content-type'], incremental: '?1' };
    const model = req.headers['e2ee-model'];
    const path = req.headers['e2ee-path'];
    let bill;
    // Inference requests carry the relay headers, and the relay pays for them.
    if (model !== undefined || path !== undefined) {
      const user = users.get(req.headers.authorization?.replace(/^Bearer /i, ''));
      if (user === undefined) return res.writeHead(401).end();
      Object.assign(headers, { authorization: `Bearer ${apiKey}`, 'e2ee-model': model, 'e2ee-path': path });
      bill = { user, model, path, usage: undefined, error: undefined, final: false };
    }
    // The sealed body is forwarded unchanged.
    const body = Buffer.concat(await req.toArray());
    await pipe(res, await upstream(target, { method: 'POST', headers, body }), bill);
    // The latest usage is what the service bills. A stream without `final` has failed.
    if (bill) onUsage(bill);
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
  const { GATEWAY_URL, RELAY_API_KEY, RELAY_USERS, PORT = '8080' } = process.env;
  const users = new Map(RELAY_USERS.split(',').map((token, i) => [token, `user-${i + 1}`]));
  createServer(createRelay({ gateway: GATEWAY_URL, apiKey: RELAY_API_KEY, users })).listen(Number(PORT));
}
