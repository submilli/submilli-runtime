import type { PostHog } from 'posthog-js';

declare global {
  interface Window { __submilliFilmGrant?: string }
}

const pendingKey = 'submilli.film-handoff.pending';
const endpoint = 'https://submilli-video-links.ehud696555.chatgpt.site/identity/exchange';
const audience = 'https://submilli.ai';
export type FilmIdentity = { recipient_id: string; attribution_source: 'recipient_link' };

export function takeFilmGrant(win: Window) {
  const grant = win.__submilliFilmGrant;
  delete win.__submilliFilmGrant;
  return grant;
}

export function pendingFilmHandoff(tab: () => Storage) {
  try { return tab().getItem(pendingKey) === '1'; } catch { return false; }
}

export function sdkConsentDenied(project: string, storage: () => Storage, cookies: () => string) {
  // PostHog's pre-initialization consent marker. Its cookie fallback uses the same key.
  const name = '__ph_opt_in_out_' + project;
  try { if (storage().getItem(name) === '0') return true; } catch {}
  try { return cookies().split(';').some(c => c.trim() === name + '=0'); } catch { return true; }
}

export async function exchangeFilmGrant(grant: string, request: typeof fetch): Promise<FilmIdentity | null> {
  if (!/^[A-Za-z0-9_-]{43}$/.test(grant)) return null;
  try {
    const response = await request(endpoint, {
      method: 'POST', mode: 'cors', credentials: 'omit', cache: 'no-store',
      redirect: 'error', referrerPolicy: 'no-referrer', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ grant, audience }), signal: AbortSignal.timeout(5000),
    });
    if (!response.ok) return null;
    const data = await response.json();
    if (data?.attribution_source !== 'recipient_link' || typeof data.recipient_id !== 'string'
      || !/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i.test(data.recipient_id)) return null;
    return { recipient_id: data.recipient_id, attribution_source: 'recipient_link' };
  } catch { return null; }
}

export function applyFilmIdentity(sdk: PostHog, identity: FilmIdentity | null, tab: () => Storage) {
  // A reload following an interrupted or rejected exchange starts a fresh anonymous visit.
  // Credit for a forwarded film link belongs to its intended recipient.
  const identified = sdk.get_property('$user_state') === 'identified' || Boolean(sdk.get_property('$user_id'));
  const reset = !identity || (identified && sdk.get_distinct_id() !== identity.recipient_id);
  if (reset) sdk.reset(true);
  if (identity) {
    sdk.identify(identity.recipient_id);
    sdk.register({ attribution_source: identity.attribution_source });
  }
  try { tab().removeItem(pendingKey); } catch {}
  return reset;
}
