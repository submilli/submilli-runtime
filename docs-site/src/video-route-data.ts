import { defineRouteMiddleware } from '@astrojs/starlight/route-data';
import {
	computeIsolatedPagination,
	isolateProductSidebar,
	normalizePathname,
	productForPathname,
} from './lib/product-routing';
import { films, videoHeadingId } from './lib/videos';

export const onRequest = defineRouteMiddleware(({ url, locals }) => {
	const route = locals.starlightRoute;
	const product = productForPathname(url.pathname);

	// Keep Submilli Agents and Submilli Runtime sidebars and prev/next pagination
	// strictly isolated from each other.
	route.sidebar = isolateProductSidebar(route.sidebar, product);
	const isolatedPagination = computeIsolatedPagination(route.sidebar, product, {
		prev: route.entry.data.prev,
		next: route.entry.data.next,
	});
	route.pagination = {
		prev: isolatedPagination.prev as typeof route.pagination.prev,
		next: isolatedPagination.next as typeof route.pagination.next,
	};

	// The product introductions live outside Markdown. Include their entry
	// points in the desktop and phone outlines just like authored headings.
	const path = normalizePathname(url.pathname);
	if (path === '/docs' || path === '/docs/runtime') {
		const title = route.head.find(({ tag }) => tag === 'title');
		if (title?.content) title.content = title.content.replace(/^Submilli /, '');
	}
	if (route.toc && path === '/docs/runtime') {
		const start = { depth: 2, slug: 'start-with', text: 'Choose a guide' };
		route.headings.unshift(start);
		route.toc.items.splice(1, 0, { ...start, children: [] });
		const reference = { depth: 2, slug: 'reference', text: 'Runtime reference' };
		route.headings.push(reference);
		route.toc.items.push({ ...reference, children: [] });
	}
	if (path !== '/docs/videos') return;

	// VideoLibrary renders these headings outside Markdown. Register them before
	// Starlight renders the desktop and mobile tables of contents.
	const headings = films.map((film) => ({ depth: 2, slug: videoHeadingId(film), text: film.title }));
	route.headings.push(...headings);
	if (route.toc && route.toc.minHeadingLevel <= 2 && route.toc.maxHeadingLevel >= 2) {
		// This collection has no overview section, only the individual videos.
		route.toc.items = headings.map((heading) => ({ ...heading, children: [] }));
	}
});
