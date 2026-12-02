import { takeFilmGrant, pendingFilmHandoff, sdkConsentDenied, exchangeFilmGrant, applyFilmIdentity, type FilmIdentity } from './film-identity';
import type { PostHog } from 'posthog-js';
import { attributionFor, mergeAttribution, safeUrl } from './analytics-utils';

const key = import.meta.env.PUBLIC_POSTHOG_KEY;
const host = import.meta.env.PUBLIC_POSTHOG_HOST;
const consentKey = 'submilli.analytics-consent.v1';
const consentCookie = 'submilli_analytics_consent';
const attributionKey = 'submilli.attribution.v1';
const filmGrant = takeFilmGrant(window);
const recoverIdentity = filmGrant === undefined && pendingFilmHandoff(() => sessionStorage);
let filmIdentity: FilmIdentity | null = null;
let filmExchange: Promise<FilmIdentity | null> | undefined;
let active = false;
// Set once the SDK has loaded and initialized.
let posthog: PostHog | undefined;
let loading = false;
// The reader's latest choice made on this page.
let readerChoice: 'allowed' | 'declined' | undefined;
// Cuts short the wait for the page to settle.
let endWait: (() => void) | undefined;
let queued: Array<{ event: string; properties: Record<string, unknown>; timestamp: Date; beforeAllow?: boolean }> = [];
let lastPageviewUrl: string | undefined;
let isTest = new URLSearchParams(location.search).get('analytics_test') === '1';
isTest ||= hasVerificationAttribution();
try {
	if (isTest) sessionStorage.setItem('submilli.analytics-test', '1');
	isTest ||= sessionStorage.getItem('submilli.analytics-test') === '1';
} catch {}

function readStorage(storageKey: string) {
	try {
		return localStorage.getItem(storageKey);
	} catch {
		return null;
	}
}

function writeStorage(storageKey: string, value: string) {
	try {
		localStorage.setItem(storageKey, value);
	} catch {
		// Analytics must never interrupt docs navigation.
	}
}

function readConsentCookie() {
	try {
		const entry = document.cookie.split('; ').find(value => value.startsWith(`${consentCookie}=`));
		return entry ? decodeURIComponent(entry.slice(consentCookie.length + 1)) : null;
	} catch {
		return null;
	}
}

function writeConsentCookie(value: 'denied' | 'granted') {
	try {
		document.cookie = `${consentCookie}=${value}; Max-Age=31536000; Path=/; SameSite=Lax; Secure`;
	} catch {}
}

function clearConsentCookie() {
	try { document.cookie = `${consentCookie}=; Max-Age=0; Path=/; SameSite=Lax; Secure`; } catch {}
}

function hasSavedDenial() {
	return readStorage(consentKey) === 'denied' || readConsentCookie() === 'denied';
}

function hasDeclined() {
	return readerChoice === 'declined' || hasSavedDenial();
}

function recordAttribution() {
	let previous: { first?: unknown; latest?: unknown } | null = null;
	try {
		previous = JSON.parse(readStorage(attributionKey) || 'null');
	} catch {
		// Ignore malformed local attribution and start a fresh record.
	}
	const attribution = mergeAttribution(previous, attributionFor(location.href, document.referrer));
	writeStorage(attributionKey, JSON.stringify(attribution));
	return attribution;
}

function hasVerificationAttribution() {
	const markers = new Set(['e2e', 'deployment_verification', 'verification', 'funnel_test', 'utm_e2e']);
	const marked = (touch: unknown) => touch && typeof touch === 'object'
		&& Object.entries(touch).some(([key, value]) => key.startsWith('utm_') && markers.has(String(value).trim().toLowerCase()));
	try {
		if (marked(Object.fromEntries(new URL(location.href).searchParams))) return true;
		const prior = JSON.parse(readStorage(attributionKey) || 'null');
		return Boolean(marked(prior?.first) || marked(prior?.latest));
	} catch {
		return false;
	}
}

function isProductionAnalyticsHost() {
	return location.hostname === 'submilli.ai';
}

function applyQueryOptOut() {
	try {
		if (new URL(location.href).searchParams.get('analytics') !== 'off') return false;
		writeStorage(consentKey, 'denied');
		writeConsentCookie('denied');
		return true;
	} catch {}
	return false;
}

function send(event: string, properties: Record<string, unknown>, timestamp?: Date) {
	if (!active || !posthog || posthog.has_opted_out_capturing()) return;
	try {
		posthog.capture(event, {
			schema_version: 1,
			is_test: isTest,
			...properties,
		}, timestamp && { timestamp });
	} catch {
		// Analytics failures must not affect the documentation experience.
	}
}

export function capture(event: string, properties: Record<string, unknown> = {}) {
	// Events from before the SDK is ready are held and sent once it is. A denial
	// saved elsewhere is rechecked before anything held goes out.
	if (!loading) send(event, properties);
	else if (readerChoice !== 'declined') queued.push({ event, properties, timestamp: new Date() });
}

function trackPageview(timestamp?: Date) {
	if (!active || !posthog || posthog.has_opted_out_capturing()) return;
	const currentUrl = safeUrl(location.href);
	if (!currentUrl || currentUrl === lastPageviewUrl) return;
	lastPageviewUrl = currentUrl;
	send('$pageview', { page_path: location.pathname, $current_url: currentUrl }, timestamp);
}

function instrumentClicks() {
	document.addEventListener('click', (event) => {
		const anchor = event.target instanceof Element ? event.target.closest('a') : null;
		if (!anchor) return;
		let url: URL;
		try {
			url = new URL(anchor.href, location.href);
		} catch {
			return;
		}
		if (!['http:', 'https:'].includes(url.protocol)) return;
		const destination = safeUrl(url.href);
		capture('link_clicked', { destination, external: url.host !== location.host });
		const cta = anchor.dataset.analyticsCta;
		if (cta) {
			const integration = anchor.dataset.analyticsIntegration;
			capture('docs_cta_clicked', {
				cta_id: cta,
				destination,
				external: url.host !== location.host,
				...(integration ? { integration } : {}),
			});
			if (cta === 'meeting') {
				capture('booking_cta_clicked', {
					cta_location: anchor.dataset.analyticsLocation || 'docs',
					booking_provider: 'google_calendar',
					destination,
					external: url.host !== location.host,
					...(integration ? { integration } : {}),
				});
			}
		}
	});
}

/** Resolves once the page has loaded and is idle, or when the reader asks for analytics. */
function pageSettled() {
	return new Promise<void>(resolve => {
		endWait = resolve;
		const whenIdle = () => {
			if (window.requestIdleCallback) window.requestIdleCallback(() => resolve(), { timeout: 2000 });
			else window.setTimeout(resolve, 200);
		};
		if (document.readyState === 'complete') return whenIdle();
		window.addEventListener('load', whenIdle, { once: true });
		// A slow embed must not hold analytics back indefinitely.
		window.setTimeout(whenIdle, 4000);
	});
}

async function loadSdk(apiKey: string, apiHost: string) {
	const sdk = (await import('posthog-js')).default;
	// The reader can opt out while the SDK is downloading.
	if (hasDeclined()) return;
	sdk.init(apiKey, {
		api_host: apiHost,
		autocapture: false,
		save_referrer: false,
		save_campaign_params: false,
		capture_pageview: false,
		capture_pageleave: false,
		disable_session_recording: Boolean(filmIdentity) || recoverIdentity || location.hostname !== 'submilli.ai' || isTest,
		enable_recording_console_log: false,
		capture_exceptions: false,
		session_recording: {
			maskAllInputs: false,
			maskInputOptions: { password: false },
			maskTextClass: '',
			maskTextSelector: '',
			blockClass: '',
			blockSelector: '',
			recordHeaders: false,
			recordBody: false,
		},
		disable_surveys: true,
		advanced_disable_feature_flags: true,
		...(Boolean(filmIdentity) || recoverIdentity ? { advanced_disable_flags: true } : {}),
		person_profiles: 'identified_only',
		persistence: 'localStorage',
		before_send(event) {
			if (!event) return event;
		  if ((filmGrant !== undefined || recoverIdentity) && !active && event.event !== '$identify') return null;
			event.properties.is_test = isTest;
			for (const field of ['$current_url', '$referrer']) {
				if (event.properties[field]) event.properties[field] = safeUrl(event.properties[field]);
			}
			return event;
		},
	});
	posthog = sdk;
}

function activate(startedAt: Date) {
	if (!posthog || hasDeclined()) return;
	if (posthog.has_opted_out_capturing()) {
		// "Allow" may have been chosen on an earlier page that closed before the SDK arrived.
		if (readerChoice !== 'allowed' && readStorage(consentKey) !== 'granted') return;
		posthog.opt_in_capturing({ captureEventName: false });
		// While the SDK was opted out, an "Allow" pressed here does not reach back.
		queued = queued.filter(held => !held.beforeAllow);
	}
	if (filmIdentity || recoverIdentity) {
		if (applyFilmIdentity(posthog, filmIdentity, () => sessionStorage)) {
		  try { localStorage.removeItem(attributionKey); } catch {}
		}
		posthog.set_config({ disable_session_recording: false, advanced_disable_flags: false });
	}
	active = true;
	const attribution = recordAttribution();
	posthog.register({ first_touch: attribution.first, latest_touch: attribution.latest });
	trackPageview(startedAt);
	for (const { event, properties, timestamp } of queued) send(event, properties, timestamp);
}

async function start() {
	if (active || loading || !key || !host || isTest || !isProductionAnalyticsHost()) return;
	loading = true;
	const startedAt = new Date();
	try {
		if (filmGrant !== undefined) {
			if (!filmGrant || hasDeclined() || sdkConsentDenied(key, () => localStorage, () => document.cookie)) return;
			filmExchange ??= exchangeFilmGrant(filmGrant, fetch);
			filmIdentity = await filmExchange;
			if (!filmIdentity || hasDeclined() || sdkConsentDenied(key, () => localStorage, () => document.cookie)) return;
		}
		// Saved before the download, so a visit that ends early keeps its campaign source.
		if (!filmIdentity && !recoverIdentity) recordAttribution();
		if (!posthog) {
			// The SDK is the largest script on a docs page. Fetch it after the page
			// has loaded so it does not compete with the text, styles, and fonts.
			if (readerChoice !== 'allowed') await pageSettled();
			if (!hasDeclined()) await loadSdk(key, host);
		}
		activate(startedAt);
	} catch {
		// Analytics failures, such as a blocked download, must not affect the page.
	} finally {
		loading = false;
		queued = [];
	}
}

function stop() {
	readerChoice = 'declined';
	active = false;
	queued = [];
	posthog?.stopSessionRecording();
	posthog?.opt_out_capturing();
}

const queryOptOut = applyQueryOptOut();

if (key && host) {
	const choice = document.getElementById('analytics-choice');
	const settings = document.getElementById('analytics-settings');
	if (settings) settings.hidden = false;
	if (!queryOptOut && !hasSavedDenial()) void start();
	settings?.addEventListener('click', () => { if (choice) choice.hidden = false; });
	document.querySelectorAll<HTMLButtonElement>('[data-consent]').forEach(button => {
		button.addEventListener('click', () => {
			const consent = button.dataset.consent;
			if (!consent) return;
			writeStorage(consentKey, consent);
			if (consent === 'granted') {
				clearConsentCookie();
				readerChoice = 'allowed';
				for (const held of queued) held.beforeAllow = true;
				endWait?.();
				void start();
			}
			else {
				writeConsentCookie('denied');
				stop();
				try { localStorage.removeItem(attributionKey); } catch {}
			}
			if (choice) choice.hidden = true;
		});
	});
	instrumentClicks();
	document.addEventListener('astro:page-load', () => trackPageview());
	window.addEventListener('storage', event => {
		if ((event.key === consentKey && event.newValue === 'denied') || (event.key === null && readStorage(consentKey) === 'denied')) {
			stop();
		}
	});
}
