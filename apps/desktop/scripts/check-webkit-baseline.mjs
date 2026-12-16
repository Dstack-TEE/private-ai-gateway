#!/usr/bin/env node
// Verify that the packaged WebAssembly engine starts and renders sign-in under PAP's CSP.
//
// Usage: node scripts/check-webkit-baseline.mjs <dist directory>
// Set PLAYWRIGHT_CORE when Playwright is installed outside the project.
import fs from "node:fs";
import http from "node:http";
import path from "node:path";

const root = path.resolve(process.argv[2] ?? "runtime/web-dist");
const { webkit } = await import(process.env.PLAYWRIGHT_CORE ?? "playwright-core");
const types = { ".wasm": "application/wasm", ".webmanifest": "application/manifest+json", ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".svg": "image/svg+xml", ".png": "image/png", ".woff2": "font/woff2" };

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
  response.setHeader("content-security-policy", "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; connect-src 'self'; script-src 'self' 'wasm-unsafe-eval'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'");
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
  for (const colorScheme of ["light", "dark"]) {
    await page.emulateMedia({ colorScheme });
    for (const width of [390, 768, 1280]) {
      await page.setViewportSize({ width, height: 820 });
      await page.getByRole("button", { name: "Sign in", exact: true }).waitFor({ timeout: 15000 });
      const password = page.locator('input[type="password"]');
      await password.fill("test");
      await page.getByRole("button", { name: "Sign in", exact: true }).click();
      await page.getByRole("button", { name: "Dismiss", exact: true }).click();
    }
  }
  console.log(`WebKit ${browser.version()} loaded the sign-in page`);
} finally {
  await browser.close();
  server.close();
}
if (failures.length) {
  console.error(failures.join("\n"));
  process.exit(1);
}
console.log("The renderer parses and mounts.");
