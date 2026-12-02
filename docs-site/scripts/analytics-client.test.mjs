import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import { attributionFor, mergeAttribution, safeUrl } from '../src/lib/analytics-utils.ts';

const settle = () => new Promise(resolve => setImmediate(resolve));

async function browser({ consent, optedOut = false, search = '', session = new Map(), hostname = 'submilli.ai', storageFailure = false, attribution, cookieStore = { value: '' }, readyState = 'complete', sdkFailure = false, deferSdk = false, idleCallback = true } = {}) {
  const storage = new Map(consent ? [['submilli.analytics-consent.v1', consent]] : []);
  if (attribution) storage.set('submilli.attribution.v1', JSON.stringify(attribution));
  const events = [], times = [], listeners = {}, buttons = {};
  const location = { href: `https://${hostname}/docs/${search}`, pathname: '/docs/', search, host: hostname, hostname };
  const storageApi = values => ({ getItem: key => { if (storageFailure) throw new Error('blocked'); return values.get(key) ?? null; }, setItem: (key, value) => { if (storageFailure) throw new Error('blocked'); values.set(key, value); }, removeItem: key => values.delete(key) });
  let options, initCount = 0, stopped = 0, sdkLoads = 0;
  const posthog = {
    init(_key, value) { options = value; initCount++; },
    has_opted_out_capturing: () => optedOut,
    opt_in_capturing() { optedOut = false; },
    opt_out_capturing() { optedOut = true; },
    stopSessionRecording() { stopped++; },
    register() {},
    capture(event, properties, captureOptions) { events.push(options.before_send({ event, properties })); times.push(captureOptions?.timestamp); },
  };
  class Element { closest() { return this; } }
  const document = {
    readyState,
    referrer: '',
    getElementById: () => ({ hidden: true, addEventListener() {} }),
    querySelectorAll: () => ['granted', 'denied'].map(consent => ({ dataset: { consent }, addEventListener(_event, fn) { buttons[consent] = fn; } })),
    addEventListener(name, fn) { listeners[name] = fn; },
    get cookie() { return cookieStore.value; },
    set cookie(value) { cookieStore.value = value.split(';', 1)[0]; },
  };
  const source = readFileSync(new URL('../src/lib/analytics-client.ts', import.meta.url), 'utf8')
    .replace(/^import .*;\n/gm, '').replace(/^export /gm, '').replace("import('posthog-js')", '__loadPosthog()').replaceAll('import.meta.env.PUBLIC_POSTHOG_KEY', "'test-key'").replaceAll('import.meta.env.PUBLIC_POSTHOG_HOST', "'https://test.invalid'");
  const js = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const timers = [];
  const window = {
    addEventListener(name, fn) { listeners[name] = fn; },
    ...(idleCallback ? { requestIdleCallback(fn) { fn(); } } : {}),
    setTimeout(fn) { timers.push(fn); },
  };
  let deliverSdk;
  const delivered = deferSdk ? new Promise(resolve => { deliverSdk = resolve; }) : undefined;
  const __loadPosthog = async () => { sdkLoads++; await delivered; if (sdkFailure) throw new Error('blocked'); return { default: posthog }; };
  const context = { __loadPosthog, attributionFor, mergeAttribution, safeUrl, location, document, window, localStorage: storageApi(storage), sessionStorage: storageApi(session), URL, URLSearchParams, Element };
  vm.runInNewContext(js, context);
  await settle();
  return { events, times, buttons, listeners, timers, location, storage, deliverSdk, capture: context.capture, get options() { return options; }, get stopped() { return stopped; }, get initCount() { return initCount; }, get sdkLoads() { return sdkLoads; }, click(cta, analyticsLocation, analyticsIntegration) { const target = new Element(); target.href = 'https://calendar.google.com/book?private=value'; target.dataset = { analyticsCta: cta, analyticsLocation, analyticsIntegration }; listeners.click({ target }); } };
}

test('default tracking deduplicates route notification and emits next route', async () => {
  const b = await browser();
  b.listeners['astro:page-load']();
  assert.equal(b.events.length, 1);
  b.location.href = 'https://submilli.ai/docs/quickstart?private=value'; b.location.pathname = '/docs/quickstart';
  b.listeners['astro:page-load']({ type: 'astro:page-load' });
  assert.equal(b.events.length, 2);
  assert.equal(b.times[1], undefined);
  assert.equal(b.events[1].properties.$current_url, 'https://submilli.ai/docs/quickstart');
  assert.equal(b.options.disable_session_recording, false);
  assert.equal(b.options.session_recording.maskAllInputs, false);
  assert.equal(b.options.session_recording.maskInputOptions.password, false);
  assert.equal(b.options.session_recording.maskTextClass, '');
  assert.equal(b.options.session_recording.maskTextSelector, '');
  assert.equal(b.options.session_recording.blockClass, '');
  assert.equal(b.options.session_recording.blockSelector, '');
  assert.equal(b.options.session_recording.recordHeaders, false);
  assert.equal(b.options.session_recording.recordBody, false);
});

test('honors saved and SDK opt-out, and explicit opt-in resumes capture', async () => {
  for (const initial of [{ consent: 'denied', optedOut: true }, { optedOut: true }]) {
    const b = await browser(initial);
    assert.equal(b.events.length, 0);
    b.buttons.granted();
    await settle();
    assert.equal(b.events.length, 1);
    b.buttons.denied(); b.click('meeting');
    assert.equal(b.events.length, 1);
    assert.equal(b.initCount, 1);
  }
});

test('meeting click retains docs and canonical booking contracts', async () => {
  const b = await browser(); b.click('meeting');
  assert.deepEqual(b.events.map(event => event.event), ['$pageview', 'link_clicked', 'docs_cta_clicked', 'booking_cta_clicked']);
  const booking = b.events.at(-1).properties;
  assert.equal(booking.cta_location, 'docs');
  assert.equal(booking.booking_provider, 'google_calendar');
  assert.equal(booking.destination, 'https://calendar.google.com/book');
});

test('invitation booking click is attributed to its actual location', async () => {
  const b = await browser(); b.click('meeting', 'docs-invitation');
  assert.equal(b.events.at(-1).properties.cta_location, 'docs-invitation');
});

test('invitation booking click carries its integration; other CTAs add none', async () => {
  const b = await browser(); b.click('meeting', 'docs-invitation', 'openai_agents');
  assert.deepEqual(b.events.slice(-2).map(event => [event.event, event.properties.integration]), [['docs_cta_clicked', 'openai_agents'], ['booking_cta_clicked', 'openai_agents']]);
  b.click('meeting'); b.click('github');
  assert.equal(b.events.slice(-5).some(event => 'integration' in event.properties), false);
});

test('invitation events use the shared capture contract and consent', async () => {
  const b = await browser();
  b.capture('docs_invitation_submitted', { page_path: '/docs/tutorials/connect-mastra/', integration: 'mastra' });
  assert.deepEqual(JSON.parse(JSON.stringify(b.events.at(-1))), { event: 'docs_invitation_submitted', properties: { schema_version: 1, is_test: false, page_path: '/docs/tutorials/connect-mastra/', integration: 'mastra' } });
  b.buttons.denied();
  b.capture('docs_invitation_dismissed', { page_path: '/docs/', integration: 'none' });
  assert.equal(b.events.at(-1).event, 'docs_invitation_submitted');
  for (const options of [{ consent: 'denied' }, { optedOut: true }, { search: '?analytics_test=1' }, { hostname: 'preview.onrender.com' }]) {
    const suppressed = await browser(options);
    suppressed.capture('docs_invitation_shown', { page_path: '/docs/', integration: 'none' });
    assert.equal(suppressed.events.some(event => event.event === 'docs_invitation_shown'), false);
  }
});

test('team opt-out link stops initialization even when storage is unavailable', async () => {
  const b = await browser({ search: '?analytics=off' });
  assert.equal(b.initCount, 0);
  assert.equal(b.storage.get('submilli.analytics-consent.v1'), 'denied');
  assert.equal(b.events.length, 0);
  assert.equal((await browser({ search: '?analytics=off', storageFailure: true })).initCount, 0);
});

test('inline query opt-out writes before analytics dependencies load', () => {
	const source = readFileSync(new URL('../src/components/Analytics.astro', import.meta.url), 'utf8');
	const inline = source.match(/<script is:inline>([\s\S]*?)<\/script>/)?.[1];
	const store = new Map();
	const cookies = { value: '' };
	vm.runInNewContext(inline, {
		URL,
		location: new URL('https://submilli.ai/docs/?analytics=off'),
		localStorage: { setItem: (key, value) => store.set(key, value) },
		document: { get cookie() { return cookies.value; }, set cookie(value) { cookies.value = value.split(';', 1)[0]; } },
	});
	assert.equal(store.get('submilli.analytics-consent.v1'), 'denied');
	assert.equal(cookies.value, 'submilli_analytics_consent=denied');
});

test('inline query opt-out still writes the cookie when localStorage throws', () => {
	const source = readFileSync(new URL('../src/components/Analytics.astro', import.meta.url), 'utf8');
	const inline = source.match(/<script is:inline>([\s\S]*?)<\/script>/)?.[1];
	const cookies = { value: '' };
	vm.runInNewContext(inline, {
		URL,
		location: new URL('https://submilli.ai/docs/?analytics=off'),
		localStorage: { setItem() { throw new Error('blocked'); } },
		document: { get cookie() { return cookies.value; }, set cookie(value) { cookies.value = value.split(';', 1)[0]; } },
	});
	assert.equal(cookies.value, 'submilli_analytics_consent=denied');
});

test('cookie denial survives a fresh context when localStorage is unavailable', async () => {
	const cookieStore = { value: '' };
	const first = await browser({ search: '?analytics=off', storageFailure: true, cookieStore });
	assert.equal(first.initCount, 0);
	assert.equal(cookieStore.value, 'submilli_analytics_consent=denied');
	const restarted = await browser({ storageFailure: true, cookieStore });
	assert.equal(restarted.initCount, 0);
});

test('explicit docs opt-in clears cookie denial', async () => {
	const cookieStore = { value: 'submilli_analytics_consent=denied' };
	const b = await browser({ consent: 'denied', cookieStore });
	b.buttons.granted();
	await settle();
	assert.equal(cookieStore.value, 'submilli_analytics_consent=');
	assert.equal(b.initCount, 1);
});

test('recordings are disabled on previews and marked verification sessions', async () => {
  for (const options of [{hostname:'localhost'}, {hostname:'preview.onrender.com'}, {search:'?analytics_test=1'}, {search:'?utm_source=verification'}, {attribution:{first:{utm_campaign:'deployment_verification'}}}, {attribution:{latest:{utm_content:'utm_e2e'}}}]) {
		const b = await browser(options);
		assert.equal(b.initCount, 0);
		assert.equal(b.events.length, 0);
		b.buttons.granted();
		await settle();
		assert.equal(b.initCount, 0);
		assert.equal(b.events.length, 0);
  }
});

test('shared opt-out immediately stops recording and event capture', async () => {
  const b = await browser();
  b.listeners.storage({key:'submilli.analytics-consent.v1',newValue:'denied'});
  b.click('meeting');
  assert.equal(b.events.length, 1);
  assert.equal(b.stopped, 1);
});

test('test marker survives full page navigation in the same tab', async () => {
  const session = new Map(); await browser({ search: '?analytics_test=1', session });
  const next = await browser({ session });
  assert.equal(next.initCount, 0);
  assert.equal(next.events.length, 0);
  next.click('github');
  assert.equal(next.events.length, 0);
  assert.equal((await browser()).events[0].properties.is_test, false);
});

test('the SDK is not fetched until the page has loaded', async () => {
  const b = await browser({ readyState: 'loading' });
  assert.equal(b.sdkLoads, 0);
  assert.equal(b.events.length, 0);
  b.listeners.load(); await settle();
  assert.equal(b.sdkLoads, 1);
  assert.deepEqual(b.events.map(event => event.event), ['$pageview']);
  b.timers.forEach(timer => timer()); await settle();
  assert.equal(b.initCount, 1);
  assert.equal(b.events.length, 1);
});

test('a slow page load still starts analytics after the fallback timer', async () => {
  const b = await browser({ readyState: 'interactive' });
  b.timers.forEach(timer => timer()); await settle();
  assert.equal(b.initCount, 1);
});

test('a click made before the SDK is ready is delivered after the pageview', async () => {
  const b = await browser({ readyState: 'loading' });
  b.click('meeting');
  assert.equal(b.events.length, 0);
  b.listeners.load(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview', 'link_clicked', 'docs_cta_clicked', 'booking_cta_clicked']);
});

test('opting out before the SDK is ready loads nothing and drops queued events', async () => {
  const b = await browser({ readyState: 'loading' });
  b.click('meeting');
  b.buttons.denied();
  b.listeners.load(); await settle();
  assert.equal(b.sdkLoads, 0);
  assert.equal(b.initCount, 0);
  assert.equal(b.events.length, 0);
  b.buttons.granted(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview']);
});

test('a click made while opted out is not sent after opting back in', async () => {
  const b = await browser({ readyState: 'loading' });
  b.buttons.denied();
  b.click('meeting');
  b.buttons.granted();
  b.listeners.load(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview']);
});

test('explicit opt-in does not wait for the page to finish loading', async () => {
  const b = await browser({ readyState: 'loading', consent: 'denied' });
  b.buttons.granted(); await settle();
  assert.equal(b.initCount, 1);
});

test('a blocked SDK download leaves the page working, and Allow tries again', async () => {
  const b = await browser({ sdkFailure: true });
  b.click('meeting');
  assert.equal(b.initCount, 0);
  assert.equal(b.events.length, 0);
  b.buttons.granted(); await settle();
  assert.equal(b.sdkLoads, 2);
});

test('Allow ends a wait that is already under way', async () => {
  const b = await browser({ readyState: 'loading' });
  assert.equal(b.sdkLoads, 0);
  b.buttons.granted(); await settle();
  assert.equal(b.sdkLoads, 1);
  assert.equal(b.initCount, 1);
});

test('opting out while the SDK is downloading initializes nothing', async () => {
  const b = await browser({ deferSdk: true });
  assert.equal(b.sdkLoads, 1);
  b.click('meeting');
  b.buttons.denied();
  b.deliverSdk(); await settle();
  assert.equal(b.initCount, 0);
  assert.equal(b.events.length, 0);
});

test('events from before an opt-out are dropped even if the reader allows again', async () => {
  const b = await browser({ deferSdk: true });
  b.click('meeting');
  b.buttons.denied(); b.buttons.granted();
  b.deliverSdk(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview']);
});

test('a denial saved without any event is honored before the SDK starts', async () => {
  for (const save of [b => b.storage.set('submilli.analytics-consent.v1', 'denied'), (_, cookieStore) => { cookieStore.value = 'submilli_analytics_consent=denied'; }]) {
    const cookieStore = { value: '' };
    const b = await browser({ readyState: 'loading', cookieStore });
    save(b, cookieStore);
    b.listeners.load(); await settle();
    assert.equal(b.sdkLoads, 0);
    assert.equal(b.events.length, 0);
  }
});

test('held events keep their own time, never earlier than the pageview', async () => {
  const b = await browser({ deferSdk: true });
  await new Promise(resolve => setTimeout(resolve, 5));
  b.click('meeting');
  const clicked = Date.now();
  await new Promise(resolve => setTimeout(resolve, 5));
  b.deliverSdk(); await settle();
  const [pageview, ...held] = b.times.map(time => time.getTime());
  assert.equal(held.length, 3);
  for (const time of held) assert.ok(pageview < time && time <= clicked);
});

test('campaign attribution is saved before the SDK is ready', async () => {
  const b = await browser({ readyState: 'loading', search: '?utm_source=launch' });
  assert.equal(b.sdkLoads, 0);
  assert.equal(JSON.parse(b.storage.get('submilli.attribution.v1')).first.utm_source, 'launch');
});

test('browsers without idle callbacks start after a short timer', async () => {
  const b = await browser({ idleCallback: false });
  assert.equal(b.sdkLoads, 0);
  b.timers.forEach(timer => timer()); await settle();
  assert.equal(b.initCount, 1);
});

test('events held while the SDK was opted out are not sent after Allow', async () => {
  const b = await browser({ optedOut: true, deferSdk: true });
  b.click('meeting');
  b.buttons.granted();
  b.deliverSdk(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview']);
});

test('a saved Allow lifts the SDK opt-out on the next page and keeps held events', async () => {
  const b = await browser({ consent: 'granted', optedOut: true, deferSdk: true });
  b.click('meeting');
  b.deliverSdk(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview', 'link_clicked', 'docs_cta_clicked', 'booking_cta_clicked']);
});

test('events made after Allow are sent even if the SDK was opted out', async () => {
  const b = await browser({ consent: 'denied', optedOut: true, deferSdk: true });
  b.buttons.granted();
  b.click('meeting');
  b.deliverSdk(); await settle();
  assert.deepEqual(b.events.map(event => event.event), ['$pageview', 'link_clicked', 'docs_cta_clicked', 'booking_cta_clicked']);
});

test('the SDK stays out of the initial script bundle', () => {
  const source = readFileSync(new URL('../src/lib/analytics-client.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /^import (?!type ).*from 'posthog-js';/m);
  assert.match(source, /await import\('posthog-js'\)/);
});
