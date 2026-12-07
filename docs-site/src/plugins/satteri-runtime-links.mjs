import { rewriteRuntimeDocsHref } from '../lib/product-routing.ts';

/**
 * Sätteri mdast plugin that rewrites pre-migration `/docs/<runtime-slug>` links
 * inside `docs/` chapters to `/docs/runtime/<runtime-slug>` at build time,
 * preserving fragments, queries, and untouched source file authorship hashes.
 *
 * @returns {import('satteri').MdastPluginDefinition}
 */
export function runtimeLinks() {
	return {
		name: 'submilli-runtime-links',
		link(node, ctx) {
			if (typeof node.url !== 'string') return;
			const rewritten = rewriteRuntimeDocsHref(node.url);
			if (rewritten !== node.url) ctx.setProperty(node, 'url', rewritten);
		},
		definition(node, ctx) {
			if (typeof node.url !== 'string') return;
			const rewritten = rewriteRuntimeDocsHref(node.url);
			if (rewritten !== node.url) ctx.setProperty(node, 'url', rewritten);
		},
	};
}
