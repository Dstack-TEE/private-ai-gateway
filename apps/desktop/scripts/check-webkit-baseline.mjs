#!/usr/bin/env node
// Loads a built renderer in the oldest WebKit the app supports (Safari 16.0,
// the macOS 13.0 minimum) and fails on syntax that engine cannot parse, which
// leaves the window blank. Every chunk is imported, including the lazy ones.
//
// Usage: node scripts/check-webkit-baseline.mjs <dist directory>
// Run it in mcr.microsoft.com/playwright:v1.27.1-focal (WebKit 16.0) with
// PLAYWRIGHT_CORE pointing at playwright-core 1.27.1's index.mjs.
import fs from "node:fs";
import http from "node:http";
import path from "node:path";

const root = path.resolve(process.argv[2] ?? "runtime/web-dist");
const { webkit } = await import(process.env.PLAYWRIGHT_CORE ?? "playwright-core");
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2" };

const server = http.createServer((request, response) => {
  const url = new URL(request.url, "http://localhost");
  // The web UI asks for a session first; without one it shows its sign-in page.
  if (url.pathname.startsWith("/api/")) {
    response.writeHead(401, { "content-type": "application/json" });
    response.end(JSON.stringify({ error: { code: "unauthorized", message: "Sign in" } }));
    return;
  }
  let file = path.join(root, decodeURIComponent(url.pathname));
  if (!file.startsWith(root) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) file = path.join(root, "index.html");
  response.writeHead(200, { "content-type": types[path.extname(file)] ?? "application/octet-stream" });
  fs.createReadStream(file).pipe(response);
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const origin = `http://127.0.0.1:${server.address().port}`;

const browser = await webkit.launch();
const failures = [];
try {
  const page = await browser.newPage();
  page.on("pageerror", (error) => failures.push(`page: ${error.message}`));
  await page.goto(origin);
  await page.waitForTimeout(2_000);
  if (!(await page.evaluate(() => document.getElementById("root")?.childElementCount ?? 0))) failures.push("the app did not mount");
  const chunks = fs.readdirSync(path.join(root, "assets")).filter((name) => name.endsWith(".js"));
  const broken = await page.evaluate(async (urls) => {
    const errors = [];
    for (const url of urls) {
      try { await import(url); } catch (error) { if (error instanceof SyntaxError) errors.push(`${url}: ${error.message}`); }
    }
    return errors;
  }, chunks.map((name) => `${origin}/assets/${name}`));
  failures.push(...broken);
  console.log(`WebKit ${browser.version()}: imported ${chunks.length} chunks`);
} finally {
  await browser.close();
  server.close();
}
if (failures.length) {
  console.error(failures.join("\n"));
  process.exit(1);
}
console.log("The renderer parses and mounts.");
