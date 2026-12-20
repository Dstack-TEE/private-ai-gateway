// An OHTTP E2EE relay that holds the API key (spec/ohttp-e2ee.md §5).
//
//   npm install @phala/aci-verifier
//   GATEWAY_URL=https://api.example.com COMPOSE_HASHES=<reviewed sha256(app_compose)>,... \
//   RELAY_API_KEY=... RELAY_USERS=<user token>,... RELAY_MODELS=<model>,... PORT=8080 \
//   node ohttp-relay.mjs
//
// Users seal requests with createOhttpFetch({ relay: { origin, holdsApiKey: true } })
// and their relay token as the API key. The relay sees each inference
// request's model, endpoint, status, and usage, never its content.
import { createServer } from 'node:http';
import { pathToFileURL } from 'node:url';

const GATEWAY_PATH = '/.well-known/ohttp-gateway';
const CORS = {
  'access-control-allow-origin': '*',
  'access-control-allow-methods': 'GET, POST',
  'access-control-allow-headers': 'authorization, content-type, incremental, e2ee-model, e2ee-path',
};
const PASSED_HEADERS = ['content-type', 'cache-control', 'incremental'];

/**
 * A Node request handler. `upstream` is a fetch to the attested gateway;
 * `users` maps relay tokens to user names; `models` is the allow-list.
 */
export function createRelay({ gateway, apiKey, users, models, upstream, onUsage = console.log }) {
  const target = new URL(GATEWAY_PATH, gateway).href;
  return async (req, res) => {
    try {
      if (new URL(req.url, 'http://relay').pathname !== GATEWAY_PATH) return reply(res, 404);
      if (req.method === 'OPTIONS') return reply(res, 204);
      // The key configuration passes through unchanged.
      if (req.method === 'GET') return await relay(res, await upstream(target), undefined);
      if (req.method !== 'POST') return reply(res, 405);
      const headers = { 'content-type': req.headers['content-type'] ?? '' };
      if (req.headers.incremental) headers.incremental = req.headers.incremental;
      const model = req.headers['e2ee-model'];
      const path = req.headers['e2ee-path'];
      let meter;
      // Inference requests carry the relay headers; the relay pays for those
      // with its own key. Anything else, such as attestation, goes without one.
      if (model !== undefined || path !== undefined) {
        if (model === undefined || path === undefined) return reply(res, 400);
        const user = users.get((req.headers.authorization ?? '').replace(/^Bearer /i, ''));
        if (user === undefined) return reply(res, 401);
        if (!models.has(model)) return reply(res, 403);
        Object.assign(headers, { authorization: `Bearer ${apiKey}`, 'e2ee-model': model, 'e2ee-path': path });
        meter = usageMeter((usage, error, final) => onUsage({ user, model, path, usage, error, final }));
      }
      // The sealed body is forwarded untouched.
      const body = Buffer.concat(await req.toArray());
      await relay(res, await upstream(target, { method: 'POST', headers, body }), meter);
    } catch (error) {
      if (res.headersSent) res.destroy(error);
      else reply(res, 502);
    }
  };
}

function reply(res, status) {
  res.writeHead(status, CORS).end();
}

/** Stream the gateway's answer to the user unchanged, showing it to `meter` on the way. */
async function relay(res, response, meter) {
  const headers = { ...CORS };
  for (const name of PASSED_HEADERS) {
    const value = response.headers.get(name);
    if (value !== null) headers[name] = value;
  }
  res.writeHead(response.status, headers);
  res.flushHeaders();
  try {
    for await (const chunk of response.body ?? []) {
      meter?.read(chunk);
      res.write(chunk);
    }
    res.end();
  } finally {
    meter?.end();
  }
}

/**
 * Reads the §5.2 events and, when the stream ends, reports the latest usage,
 * which is what the service bills, any error class, and whether the stream
 * reached its `final` event. A stream that ends without it has failed.
 */
function usageMeter(report) {
  const decoder = new TextDecoder();
  let text = '';
  let usage;
  let error;
  let final = false;
  return {
    read(chunk) {
      text += decoder.decode(chunk, { stream: true });
      const events = text.split('\n\n');
      text = events.pop();
      for (const event of events) {
        const data = event.split('\n').filter((line) => line.startsWith('data:')).map((line) => line.slice(5)).join('\n');
        if (!data) continue;
        const parsed = JSON.parse(data);
        usage = parsed.usage ?? usage;
        error = parsed.error ?? error;
        final ||= parsed.final === true;
      }
    },
    end() {
      report(usage, error, final);
    },
  };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { connectAci } = await import('@phala/aci-verifier/node');
  const { GATEWAY_URL, COMPOSE_HASHES, RELAY_API_KEY, RELAY_USERS, RELAY_MODELS, PORT = '8080' } = process.env;
  if (!COMPOSE_HASHES) throw new Error('set COMPOSE_HASHES to the gateway releases you accept');
  // Verify the gateway and pin its TLS key (ACI §9.1): the status and usage
  // the relay bills from arrive outside the seal.
  const aci = await connectAci({
    baseURL: GATEWAY_URL,
    policy: { acceptedComposeHashes: COMPOSE_HASHES.split(',') },
    // Receipts and verified-serving constraints travel inside the seal.
    serving: { requireVerified: false, requireReceipt: false },
  });
  const users = new Map(RELAY_USERS.split(',').map((token, i) => [token, `user-${i + 1}`]));
  const handler = createRelay({
    gateway: GATEWAY_URL,
    apiKey: RELAY_API_KEY,
    users,
    models: new Set(RELAY_MODELS.split(',')),
    upstream: aci.fetch,
  });
  createServer(handler).listen(Number(PORT), () => console.log(`relay on :${PORT} for ${GATEWAY_URL}`));
}
