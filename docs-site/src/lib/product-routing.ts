import { legacyDocsRoutes, movedRuntimeRoutes } from './legacy-docs.ts';

export type DocsProduct = 'agents' | 'runtime';

export const PRODUCT_LABELS: Record<DocsProduct, string> = {
	agents: 'Submilli Agents',
	runtime: 'Submilli Runtime',
};

export interface SidebarLinkLike {
	type: 'link';
	label: string;
	href: string;
	isCurrent: boolean;
	badge?: unknown;
	attrs?: Record<string, unknown>;
}

export interface SidebarGroupLike {
	type: 'group';
	label: string;
	entries: SidebarEntryLike[];
	collapsed?: boolean;
	badge?: unknown;
}

export type SidebarEntryLike = SidebarLinkLike | SidebarGroupLike;

export interface PaginationLinkConfig {
	label?: string;
	link?: string;
}

export interface PaginationConfig {
	prev?: boolean | string | PaginationLinkConfig;
	next?: boolean | string | PaginationLinkConfig;
}

export function normalizePathname(pathname: string): string {
	return pathname.replace(/\/+$/, '') || '/';
}

export function productForPathname(pathname: string): DocsProduct {
	const normalized = normalizePathname(pathname);
	if (
		normalized === '/docs/runtime' ||
		normalized.startsWith('/docs/runtime/') ||
		normalized === '/docs/videos'
	) {
		return 'runtime';
	}
	return 'agents';
}

export function productForSlug(slug: string): DocsProduct {
	const normalized = slug.replace(/^\/+|\/+$/g, '');
	if (normalized === 'runtime' || normalized.startsWith('runtime/') || normalized === 'videos') {
		return 'runtime';
	}
	return 'agents';
}

export function productLabel(product: DocsProduct): string {
	return PRODUCT_LABELS[product];
}

/** Map a source slug from `docs/` into its published two-product collection slug. */
export function runtimeSlugFromSource(sourceSlug: string): string {
	if (sourceSlug === 'videos') return 'videos';
	if (sourceSlug === '') return 'runtime';
	return `runtime/${sourceSlug}`;
}

/**
 * Rewrite a pre-migration `/docs/<runtime-slug>` or `https://submilli.ai/docs/<runtime-slug>`
 * link to its canonical `/docs/runtime/<runtime-slug>` destination while preserving
 * queries, fragments, and external origins.
 */
export function rewriteRuntimeDocsHref(href: string): string {
	if (!href || href.startsWith('#') || href.startsWith('?')) return href;

	const absoluteMatch = /^https:\/\/submilli\.ai(\/docs(?:\/[^?#]*)?)([?#].*)?$/.exec(href);
	const relativeMatch = !absoluteMatch ? /^(\/docs(?:\/[^?#]*)?)([?#].*)?$/.exec(href) : null;
	const match = absoluteMatch ?? relativeMatch;
	if (!match) return href;

	const rawPath = match[1];
	const suffix = match[2] ?? '';
	const stripped = rawPath.replace(/\/+$/, '');
	if (!stripped.startsWith('/docs/')) return href;

	const rel = stripped.slice('/docs'.length);
	const mapped = movedRuntimeRoutes[rel] ?? legacyDocsRoutes[rel];
	if (!mapped) return href;

	const targetPath = rawPath.endsWith('/') ? mapped : mapped.replace(/\/$/, '');
	return absoluteMatch ? `https://submilli.ai${targetPath}${suffix}` : `${targetPath}${suffix}`;
}

/** Rewrite moved Runtime URLs inside coding-agent prompt blocks. */
export function rewriteRuntimeUrlsInPrompt(prompt: string): string {
	return prompt.replace(/https:\/\/submilli\.ai\/docs\/[^\s)"'`]+/g, (matched) => {
		const clean = matched.replace(/[.,;:!?]+$/, '');
		const trailing = matched.slice(clean.length);
		return rewriteRuntimeDocsHref(clean) + trailing;
	});
}

/**
 * Return ONLY the sidebar entries belonging to the active product.
 * Expects `astro.config.mjs` to define top-level `Submilli Agents` and `Submilli Runtime` groups.
 */
export function isolateProductSidebar<T extends SidebarEntryLike>(
	sidebar: T[],
	product: DocsProduct,
): T[] {
	const agentsGroup = sidebar.find(
		(entry): entry is T & SidebarGroupLike =>
			entry.type === 'group' && entry.label === PRODUCT_LABELS.agents,
	);
	const runtimeGroup = sidebar.find(
		(entry): entry is T & SidebarGroupLike =>
			entry.type === 'group' && entry.label === PRODUCT_LABELS.runtime,
	);

	if (product === 'agents') {
		return agentsGroup ? (agentsGroup.entries as T[]) : sidebar;
	}
	return runtimeGroup ? (runtimeGroup.entries as T[]) : sidebar;
}

export function flattenSidebarLinks(entries: SidebarEntryLike[]): SidebarLinkLike[] {
	const links: SidebarLinkLike[] = [];
	for (const entry of entries) {
		if (entry.type === 'group') {
			links.push(...flattenSidebarLinks(entry.entries));
		} else {
			links.push(entry);
		}
	}
	return links;
}

function isLinkInProductPagination(href: string, product: DocsProduct): boolean {
	if (!href.startsWith('/docs')) return false;
	const normalized = normalizePathname(href);
	if (normalized === '/docs/videos') return false;
	return productForPathname(normalized) === product;
}

function applyPaginationOverride(
	candidate: SidebarLinkLike | undefined,
	config: boolean | string | PaginationLinkConfig | undefined,
): SidebarLinkLike | undefined {
	if (config === false) return undefined;
	if (config === true || config === undefined) return candidate;
	if (typeof config === 'string') {
		return candidate ? { ...candidate, label: config } : undefined;
	}
	if (candidate) {
		return {
			...candidate,
			label: config.label ?? candidate.label,
			href: config.link ?? candidate.href,
			attrs: {},
		};
	}
	if (config.link && config.label) {
		return {
			type: 'link',
			label: config.label,
			href: config.link,
			isCurrent: false,
			attrs: {},
		};
	}
	return undefined;
}

/**
 * Recompute `prev` and `next` pagination strictly within the active product's
 * isolated sidebar so pagination never crosses between Submilli Agents and Submilli Runtime.
 */
export function computeIsolatedPagination(
	isolatedSidebar: SidebarEntryLike[],
	product: DocsProduct,
	config: PaginationConfig = {},
): { prev: SidebarLinkLike | undefined; next: SidebarLinkLike | undefined } {
	const links = flattenSidebarLinks(isolatedSidebar).filter((link) =>
		isLinkInProductPagination(link.href, product),
	);
	const currentIndex = links.findIndex((link) => link.isCurrent);
	const prevCandidate = currentIndex > 0 ? links[currentIndex - 1] : undefined;
	const nextCandidate =
		currentIndex >= 0 && currentIndex < links.length - 1 ? links[currentIndex + 1] : undefined;
	return {
		prev: applyPaginationOverride(prevCandidate, config.prev),
		next: applyPaginationOverride(nextCandidate, config.next),
	};
}
