// Click-to-paint time on the built site, the lab stand-in for INP. Lighthouse's
// page-load run clicks nothing, so it cannot measure this.
//
// Run after a build: `npm run check:interaction-latency`. Uses the installed
// Google Chrome; set CHROME_PATH to use another Chromium.
import { appendFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { preview } from 'astro';
import { chromium } from 'playwright-core';

const BUDGET_MS = 200; // The upper bound of a "good" INP.
const CPU_SLOWDOWN = 4;
const RUNS = 3;

const desktop = { viewport: { width: 1280, height: 800 } };
const phone = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };

// `worked` proves the click did its job, so a broken control cannot pass as a fast one.
const scenarios = [
	// Plain text has no effect to check.
	{ name: 'Click body text', path: '/docs/runtime/tutorials/connect-deepagents/', device: desktop, selector: '.sl-markdown-content p' },
	{ name: 'Switch theme', path: '/docs/runtime/quickstart/', device: desktop, selector: '.theme-toggle',
		state: () => document.documentElement.dataset.theme, worked: (before, after) => before !== after },
	{ name: 'Open search', path: '/docs/runtime/quickstart/', device: desktop, selector: 'button[data-open-modal]',
		state: () => Boolean(document.querySelector('dialog[open]')), worked: (_, open) => open },
	{ name: 'Open search (Agents home)', path: '/docs/', device: desktop, selector: 'button[data-open-modal]',
		state: () => Boolean(document.querySelector('dialog[open]')), worked: (_, open) => open },
	{ name: 'Copy a code block', path: '/docs/runtime/quickstart/', device: desktop, selector: '.expressive-code .copy button',
		state: () => Boolean(document.querySelector('.expressive-code .copy .feedback')), worked: (_, confirmed) => confirmed },
	{ name: 'Open the menu on a phone', path: '/docs/runtime/quickstart/', device: phone, selector: 'starlight-menu-button button',
		state: () => document.querySelector('starlight-menu-button')?.getAttribute('aria-expanded'), worked: (_, expanded) => expanded === 'true' },
];

async function measure(browser, origin, scenario) {
	const context = await browser.newContext(scenario.device);
	try {
		// Third-party embeds would make the result depend on someone else's server.
		await context.route(url => url.origin !== origin, route => route.abort());
		await context.grantPermissions(['clipboard-write'], { origin });
		await context.addInitScript(() => {
			window.__interaction = { clicked: false, timed: false, duration: 0 };
			addEventListener('click', () => { window.__interaction.clicked = true; }, true);
			const record = list => {
				for (const entry of list.getEntries()) {
					// Chrome reports the first input however fast it was, which proves timing works.
					if (entry.entryType === 'first-input') window.__interaction.timed = true;
					else if (!entry.interactionId) continue;
					window.__interaction.duration = Math.max(window.__interaction.duration, entry.duration);
				}
			};
			new PerformanceObserver(record).observe({ type: 'first-input' });
			new PerformanceObserver(record).observe({ type: 'event', durationThreshold: 16 });
		});
		const page = await context.newPage();
		const response = await page.goto(origin + scenario.path, { waitUntil: 'networkidle' });
		if (!response?.ok()) throw new Error(`${scenario.path} returned ${response?.status()}; build the site first`);
		const target = page.locator(scenario.selector).first();
		await target.scrollIntoViewIfNeeded();
		const before = scenario.state && await page.evaluate(scenario.state);
		const cdp = await context.newCDPSession(page);
		await cdp.send('Emulation.setCPUThrottlingRate', { rate: CPU_SLOWDOWN });
		await target.click();
		// Entries arrive after the paint they describe, so wait for two frames first:
		// a fixed delay alone can read before a very slow paint has happened.
		await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
		await page.waitForTimeout(500);
		const { clicked, timed, duration } = await page.evaluate(() => window.__interaction);
		if (!clicked) throw new Error('the click never reached the page');
		if (!timed) throw new Error('Chrome reported no timing for the click');
		if (scenario.worked && !scenario.worked(before, await page.evaluate(scenario.state))) {
			throw new Error('the click had no effect');
		}
		return duration;
	} finally {
		await context.close();
	}
}

const median = values => values.toSorted((a, b) => a - b)[Math.floor(values.length / 2)];

const server = await preview({
	root: fileURLToPath(new URL('..', import.meta.url)),
	logLevel: 'error',
	server: { host: '127.0.0.1', port: 0 },
});
const origin = `http://127.0.0.1:${server.port}`;
const browser = await chromium.launch(process.env.CHROME_PATH
	? { executablePath: process.env.CHROME_PATH }
	: { channel: 'chrome' });
const rows = [];
let failed = false;
try {
	for (const scenario of scenarios) {
		try {
			const runs = [];
			for (let run = 0; run < RUNS; run += 1) runs.push(await measure(browser, origin, scenario));
			const result = median(runs);
			failed ||= result > BUDGET_MS;
			rows.push([scenario.name, `${result} ms`, result > BUDGET_MS ? 'over budget' : 'ok']);
		} catch (error) {
			failed = true;
			rows.push([scenario.name, '-', `could not measure: ${error.message.split('\n')[0]}`]);
		}
	}
} finally {
	await browser.close();
	await server.stop();
}

const report = [
	`Click response, median of ${RUNS} runs with the CPU slowed ${CPU_SLOWDOWN}x (budget ${BUDGET_MS} ms)`,
	'',
	'| Interaction | Time | Result |',
	'| --- | --- | --- |',
	...rows.map(row => `| ${row.join(' | ')} |`),
].join('\n');
console.log(report);
if (process.env.GITHUB_STEP_SUMMARY) await appendFile(process.env.GITHUB_STEP_SUMMARY, `${report}\n`);
process.exitCode = failed ? 1 : 0;
