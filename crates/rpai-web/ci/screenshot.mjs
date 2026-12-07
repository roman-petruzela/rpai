// Headless screenshots of the Ratzilla web client, used by .github/workflows/web.yml.
// Usage: node screenshot.mjs <outDir>
// Playwright is resolved from $PW_ROOT (a temp dir where it was installed), so nothing is added to the repo.
import { createRequire } from 'node:module';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const require = createRequire(join(process.env.PW_ROOT, 'package.json'));
const { chromium } = require('playwright');

const BASE = 'http://127.0.0.1:8081/';
const OUT = process.argv[2] ?? join(process.env.RUNNER_TEMP ?? '/tmp', 'web-out');
const SHOTS = [
  ['screenshot.png', BASE],
  ['screenshot-canvas.png', `${BASE}?backend=canvas`],
];

mkdirSync(OUT, { recursive: true });
const logLines = [];
const log = (line) => {
  console.log(line);
  logLines.push(line);
};

const browser = await chromium.launch({
  headless: true,
  args: ['--use-gl=swiftshader', '--enable-unsafe-swiftshader', '--ignore-gpu-blocklist'],
});

let failed = false;
try {
  for (const [name, url] of SHOTS) {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    page.on('console', (m) => log(`[${name}] console.${m.type()}: ${m.text()}`));
    page.on('pageerror', (e) => log(`[${name}] pageerror: ${e.stack ?? e.message}`));
    log(`[${name}] open ${url}`);
    await page.goto(url, { waitUntil: 'load' });
    await page.waitForTimeout(6000);
    await page.screenshot({ path: join(OUT, name) });
    log(`[${name}] saved ${join(OUT, name)}`);
    await page.close();
  }
} catch (e) {
  failed = true;
  log(`script error: ${e.stack ?? e}`);
} finally {
  await browser.close();
  writeFileSync(join(OUT, 'console.log'), logLines.join('\n') + '\n');
}

process.exitCode = failed ? 1 : 0;
