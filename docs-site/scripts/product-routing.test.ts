import assert from 'node:assert/strict';
import { readdir, readFile } from 'node:fs/promises';
import test from 'node:test';
import { findGuides } from '../src/lib/search-guides.ts';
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

test('ambiguous search suggestions prioritize the current product and respect explicit filters', () => {
	for (const product of ['agents', 'runtime'] as const) {
		assert.equal(findGuides('quickstart', product)[0].path, product === 'agents' ? 'agents/first-agent/' : 'runtime/quickstart/');
		assert.equal(findGuides('permissions', product)[0].path.split('/')[0], product);
		assert.equal(findGuides('', product, 'runtime').length, 2);
		assert.deepEqual(findGuides('connect slack', product, 'runtime'), []);
	}
});

test('pasted setup errors lead directly to the recovery step', () => {
	for (const query of ['Sign in with Google', 'Sign in with Microsoft', 'invited email']) {
		assert.equal(findGuides(query, 'agents')[0].path, 'agents/quickstart/#sign-in-to-your-workspace');
	}
	assert.equal(findGuides("can't create an agent", 'agents')[0].path, 'agents/quickstart/#you-can-sign-in-but-cant-create-an-agent');
	assert.equal(findGuides('403 not_a_user', 'runtime')[0].path, 'agents/quickstart/#sign-in-returns-not_a_user');
	assert.equal(findGuides('Get access to your assistant', 'agents')[0].path, 'agents/quickstart/#get-access-to-your-assistant');
	assert.equal(findGuides('SUBMILLI_SERVER_TOKEN is not set', 'agents')[0].path, 'runtime/server/connect-the-cli/#give-it-the-token');
	assert.deepEqual(findGuides('error-no-such-term', 'runtime'), []);
});

test('first tasks have a direct guide even when the reader uses a question', () => {
	assert.equal(findGuides('How do I run my first agent?', 'agents')[0].path, 'agents/first-agent/');
	for (const query of ['What is Submilli Agents?', 'Agents overview']) {
		assert.equal(findGuides(query, 'agents')[0].path, '');
	}
	assert.equal(findGuides('workspace setup', 'agents')[0].path, 'agents/quickstart/');
	assert.equal(findGuides('Install the CLI', 'agents')[0].path, 'runtime/install/');
	assert.equal(findGuides('API trigger', 'agents')[0].path, 'agents/channels-and-triggers/#call-an-agent-from-your-backend-with-an-api-trigger');
});

test('Console labels lead to the evidence in the first agent session', () => {
	for (const query of ['Inspect session', 'What happened', 'No sessions', 'PermissionDeniedError']) {
		assert.equal(findGuides(query, 'agents')[0].path, 'agents/quickstart/#find-the-program-results');
	}
});

test('Concept questions lead to the reference even from Runtime', () => {
	assert.equal(findGuides('What is a Skill?', 'agents')[0].path, 'agents/reference/concepts/#skills-and-reusable-code');
	for (const query of ['what is a space', 'how do spaces work', 'Space roles', 'workspace grants']) {
		assert.equal(findGuides(query, 'runtime')[0].path, 'agents/reference/concepts/#spaces-and-declarative-yaml');
		assert.deepEqual(findGuides(query, 'agents', 'runtime'), []);
	}
});
