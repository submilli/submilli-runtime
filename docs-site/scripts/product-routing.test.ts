import assert from 'node:assert/strict';
import { readdir, readFile } from 'node:fs/promises';
import test from 'node:test';
import { parseFrontmatter } from 'astro/markdown';
import { legacyDocsRoutes, movedRuntimeRoutes } from '../src/lib/legacy-docs.ts';
import {
	computeIsolatedPagination,
	isolateProductSidebar,
	productForPathname,
	rewriteRuntimeDocsHref,
	rewriteRuntimeUrlsInPrompt,
	type SidebarEntryLike,
} from '../src/lib/product-routing.ts';

test('productForPathname routes /docs/ and /docs/agents/* to Agents and /docs/runtime/* to Runtime', () => {
	assert.equal(productForPathname('/docs/'), 'agents');
	assert.equal(productForPathname('/docs'), 'agents');
	assert.equal(productForPathname('/docs/agents/quickstart/'), 'agents');
	assert.equal(productForPathname('/docs/agents/workspace-mcp/'), 'agents');
	assert.equal(productForPathname('/docs/runtime/'), 'runtime');
	assert.equal(productForPathname('/docs/runtime'), 'runtime');
	assert.equal(productForPathname('/docs/runtime/quickstart/'), 'runtime');
	assert.equal(productForPathname('/docs/videos/'), 'runtime');
});

test('every pre-existing Runtime doc in docs/ has a single-hop redirect and /docs/ is never redirected', async () => {
	assert.equal('/' in legacyDocsRoutes, false);
	assert.equal('' in legacyDocsRoutes, false);
	const docsDir = new URL('../../docs/', import.meta.url);
	const files = (await readdir(docsDir, { recursive: true })).filter(
		(file) => file.endsWith('.md') && file !== 'WRITING.md',
	);
	for (const file of files) {
		const { frontmatter } = parseFrontmatter(await readFile(new URL(file, docsDir), 'utf8'));
		if (frontmatter.sidebar?.hidden === true) continue;
		const slug = String(frontmatter.slug ?? '');
		if (slug === '' || slug === 'videos') continue;
		assert.equal(
			movedRuntimeRoutes[`/${slug}`],
			`/docs/runtime/${slug}/`,
			`Missing single-hop moved Runtime redirect for /${slug}`,
		);
		assert.equal(legacyDocsRoutes[`/${slug}`], `/docs/runtime/${slug}/`);
	}
	// Ensure no redirect target chains into another redirect source.
	for (const [source, target] of Object.entries(legacyDocsRoutes)) {
		const targetRel = target.replace(/^\/docs/, '').replace(/\/$/, '');
		assert.equal(targetRel in legacyDocsRoutes, false, `Multi-hop redirect detected: ${source} -> ${target}`);
	}
});

test('rewriteRuntimeDocsHref rewrites moved Runtime links while preserving anchors, queries, and Agents links', () => {
	assert.equal(rewriteRuntimeDocsHref('/docs/why'), '/docs/runtime/why');
	assert.equal(rewriteRuntimeDocsHref('/docs/quickstart/'), '/docs/runtime/quickstart/');
	assert.equal(
		rewriteRuntimeDocsHref('/docs/reference/permissions#approvals'),
		'/docs/runtime/reference/permissions#approvals',
	);
	assert.equal(
		rewriteRuntimeDocsHref('https://submilli.ai/docs/tutorials/connect-deepagents/?x=1#setup'),
		'https://submilli.ai/docs/runtime/tutorials/connect-deepagents/?x=1#setup',
	);
	assert.equal(rewriteRuntimeDocsHref('/docs/'), '/docs/');
	assert.equal(rewriteRuntimeDocsHref('/docs/agents/workspace-mcp/'), '/docs/agents/workspace-mcp/');
	assert.equal(rewriteRuntimeDocsHref('/docs/runtime/why/'), '/docs/runtime/why/');
	assert.equal(rewriteRuntimeDocsHref('https://example.com/docs/why'), 'https://example.com/docs/why');
	assert.equal(
		rewriteRuntimeUrlsInPrompt('Read https://submilli.ai/docs/tutorials/connect-mastra/ as source.'),
		'Read https://submilli.ai/docs/runtime/tutorials/connect-mastra/ as source.',
	);
	assert.equal(
		rewriteRuntimeUrlsInPrompt('Read https://submilli.ai/docs/agents/workspace-mcp/ as source.'),
		'Read https://submilli.ai/docs/agents/workspace-mcp/ as source.',
	);
});

test('sidebar and pagination stay strictly isolated between Submilli Agents and Submilli Runtime', () => {
	const fullSidebar: SidebarEntryLike[] = [
		{
			type: 'group',
			label: 'Submilli Agents',
			entries: [
				{ type: 'link', label: 'Overview', href: '/docs/', isCurrent: false },
				{ type: 'link', label: 'Security and approvals', href: '/docs/agents/security/', isCurrent: true },
			],
		},
		{
			type: 'group',
			label: 'Submilli Runtime',
			entries: [
				{ type: 'link', label: 'Overview', href: '/docs/runtime/', isCurrent: false },
				{ type: 'link', label: 'Why Submilli', href: '/docs/runtime/why/', isCurrent: false },
				{ type: 'link', label: 'Video library', href: '/docs/videos/', isCurrent: false },
			],
		},
	];

	const agentsSidebar = isolateProductSidebar(fullSidebar, 'agents');
	assert.equal(agentsSidebar.length, 2);
	assert.ok(agentsSidebar.every((entry) => entry.label !== 'Submilli Runtime'));
	const agentsPagination = computeIsolatedPagination(agentsSidebar, 'agents');
	assert.equal(agentsPagination.prev?.href, '/docs/');
	assert.equal(agentsPagination.next, undefined);

	const runtimeSidebar = isolateProductSidebar(
		[
			fullSidebar[0],
			{
				type: 'group',
				label: 'Submilli Runtime',
				entries: [
					{ type: 'link', label: 'Overview', href: '/docs/runtime/', isCurrent: true },
					{ type: 'link', label: 'Why Submilli', href: '/docs/runtime/why/', isCurrent: false },
					{ type: 'link', label: 'Video library', href: '/docs/videos/', isCurrent: false },
				],
			},
		],
		'runtime',
	);
	assert.ok(runtimeSidebar.every((entry) => entry.label !== 'Submilli Agents'));
	const runtimePagination = computeIsolatedPagination(runtimeSidebar, 'runtime');
	assert.equal(runtimePagination.prev, undefined);
	assert.equal(runtimePagination.next?.href, '/docs/runtime/why/');
});
