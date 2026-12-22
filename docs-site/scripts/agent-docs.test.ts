import assert from 'node:assert/strict';
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { test } from 'node:test';
import { parse, postprocess, preprocess } from 'micromark';
import { gfm } from 'micromark-extension-gfm';
import { parseFrontmatter } from 'astro/markdown';
import {
	createAgentDocs,
	docsAgentsDirectory,
	docsRuntimeDirectory,
	markdownPath,
	readChapters,
	type Chapter,
} from '../src/lib/agent-docs.ts';
import { runtimeSlugFromSource } from '../src/lib/product-routing.ts';

test('the index and exports cover both Submilli Agents (first) and Submilli Runtime (second)', async () => {
	const expectedPaths: string[] = [];
	const hiddenPaths: string[] = [];

	for (const file of (await readdir(docsAgentsDirectory, { recursive: true })).filter((f) => f.endsWith('.md'))) {
		const { frontmatter } = parseFrontmatter(await readFile(new URL(file, docsAgentsDirectory), 'utf8'));
		const path = markdownPath(frontmatter.slug);
		(frontmatter.sidebar?.hidden ? hiddenPaths : expectedPaths).push(path);
	}
	for (const file of (await readdir(docsRuntimeDirectory, { recursive: true })).filter(
		(f) => f.endsWith('.md') && f !== 'WRITING.md',
	)) {
		const { frontmatter } = parseFrontmatter(await readFile(new URL(file, docsRuntimeDirectory), 'utf8'));
		const path = markdownPath(runtimeSlugFromSource(frontmatter.slug));
		(frontmatter.sidebar?.hidden ? hiddenPaths : expectedPaths).push(path);
	}

	const chapters = await readChapters();
	const outputs = createAgentDocs(chapters);
	const index = outputs.get('/docs/llms.txt')!;
	const links = [...index.matchAll(/^- \[.*\]\(https:\/\/submilli\.ai([^)]*)\): (.+)$/gm)];
	assert.deepEqual(links.map((link) => link[1]).sort(), expectedPaths.sort());
	assert.deepEqual([...outputs.keys()].filter((path) => path.endsWith('.md')).sort(), expectedPaths);

	// Submilli Agents must appear first in llms.txt and llms-full.txt, followed by Submilli Runtime.
	assert.equal(chapters[0].slug, '');
	assert.equal(chapters[0].product, 'agents');
	assert.ok(index.indexOf('## Submilli Agents') > 0);
	assert.ok(index.indexOf('## Submilli Runtime') > index.indexOf('## Submilli Agents'));
	const lastAgentsIdx = chapters.findLastIndex((chapter) => chapter.product === 'agents');
	const firstRuntimeIdx = chapters.findIndex((chapter) => chapter.product === 'runtime');
	assert.ok(lastAgentsIdx >= 4 && firstRuntimeIdx === lastAgentsIdx + 1);
	assert.equal(chapters[firstRuntimeIdx].slug, 'runtime');
	assert.ok(
		chapters.findIndex((chapter) => chapter.slug === 'runtime/application') <
			chapters.findIndex((chapter) => chapter.slug === 'runtime/blueprints/start-a-blueprint'),
	);

	const full = outputs.get('/docs/llms-full.txt')!;
	assert.match(index, /## Submilli Agents\n\nRun business agents/);
	assert.match(index, /## Submilli Runtime\n\nSelf-host .*does not include the learning loop/);
	assert.ok(full.startsWith('# Submilli Agents\n'));
	assert.deepEqual(full.match(/^# Submilli (?:Agents|Runtime)$/gm), ['# Submilli Agents', '# Submilli Runtime']);
	const boundary = full.indexOf('\n# Submilli Runtime\n');
	assert.ok(boundary > full.indexOf('Source: https://submilli.ai/docs/agents/reference/api.md'));
	assert.ok(boundary < full.indexOf('Source: https://submilli.ai/docs/runtime.md'));
	assert.ok(
		full.indexOf('Source: https://submilli.ai/docs/agents/security.md') <
			full.indexOf('Source: https://submilli.ai/docs/runtime.md'),
	);

	const videosMd = outputs.get('/docs/videos.md')!;
	assert.ok(videosMd.includes('Submilli Runtime'), 'videos.md includes product name');
	const watchUrls = [...videosMd.matchAll(/^- \*\*Watch:\*\* (https:\/\/\S+)$/gm)].map((m) => new URL(m[1]));
	assert.ok(watchUrls.length >= 1, 'videos.md lists published watch URLs');
	for (const url of watchUrls) {
		assert.equal(url.origin, 'https://submilli-videos.onrender.com', 'videos.md watch URL uses video host');
		assert.ok(url.pathname.startsWith('/watch/'), 'videos.md uses watch paths');
		assert.ok(!url.pathname.startsWith('/embed/'), 'videos.md avoids embed paths');
	}
	assert.ok(!videosMd.includes('/docs/videos.md#video-support-demo-title'), 'videos.md avoids broken self-anchor');
	assert.ok(!videosMd.includes('<!-- VideoLibrary renders'), 'videos.md replaces placeholder comment');

	for (const path of expectedPaths) {
		const markdown = outputs.get(path)!;
		assert.match(markdown, /^# .+\n/);
		assert.ok(full.includes(markdown));
	}
	for (const path of hiddenPaths) {
		assert.ok(!outputs.has(path));
		assert.ok(!index.includes(`https://submilli.ai${path}`));
		assert.ok(!full.includes(`Source: https://submilli.ai${path}\n`));
	}
});

test('Agents prose avoids semicolons while code examples stay intact', async () => {
	function semicolonLines(body: string) {
		const parser = parse({ extensions: [gfm()] });
		const events = postprocess(parser.document().write(preprocess()(body, 'utf8', true)));
		return events.flatMap(([event, token]) =>
			event === 'enter' && token.type === 'data' && body.slice(token.start.offset, token.end.offset).includes(';')
				? [token.start.line] : []);
	}
	assert.deepEqual(semicolonLines('One; two.\n\n`a;`\n\n```ts\na();\n```'), [1]);
	for (const chapter of await readChapters(docsAgentsDirectory)) {
		assert.deepEqual(semicolonLines(chapter.body), [], chapter.file);
	}
});

test('link rewriting preserves examples and callouts, resolves anchors, and rewrites legacy Runtime links', () => {
	const code = '```ts title="example.ts"\nconst link = "[next](/docs/next)";\n```';
	const body = [
		'[next](/docs/next#section)',
		'[relative](next?example=1#section)',
		'[hidden](/docs/hidden)',
		'[local](#section)',
		'[root](/docs/)',
		'[runtime-ref](/docs/reference/permissions#approvals)',
		'[reference][next]',
		'[next]: /docs/next "Next chapter"',
		'![image](/image.svg)',
		'[external](https://example.com)',
		'`[literal](/docs/next)`',
		':::note\nKeep this callout.\n:::',
		code,
	].join('\n\n');
	const output = createAgentDocs([
		chapter('current', body),
		chapter('next'),
		chapter('runtime/reference/permissions'),
		chapter(''),
	]).get('/docs/current.md')!;
	assert.ok(output.includes('(https://submilli.ai/docs/next.md#section)'));
	assert.ok(output.includes('(https://submilli.ai/docs/next.md?example=1#section)'));
	assert.ok(output.includes('(https://submilli.ai/docs/hidden)'));
	assert.ok(output.includes('(https://submilli.ai/docs/current.md#section)'));
	assert.ok(output.includes('(https://submilli.ai/docs/index.md)'));
	assert.ok(output.includes('(https://submilli.ai/docs/runtime/reference/permissions.md#approvals)'));
	assert.ok(output.includes('[next]: https://submilli.ai/docs/next.md "Next chapter"'));
	assert.ok(output.includes('![image](https://submilli.ai/image.svg)'));
	assert.ok(output.includes('[external](https://example.com)'));
	assert.ok(output.includes('`[literal](/docs/next)`'));
	assert.ok(output.includes(':::note\nKeep this callout.\n:::'));
	assert.ok(output.includes(code));
});

test('hidden stubs need no description; malformed and colliding published slugs fail', async () => {
	const directory = await mkdtemp(join(tmpdir(), 'submilli-agent-docs-'));
	const url = pathToFileURL(`${directory}/`);
	try {
		await writeFile(join(directory, 'hidden.md'), '---\ntitle: Stub\nsidebar:\n  hidden: true\n---\nStub.');
		await writeFile(join(directory, 'WRITING.md'), '# Contributor writing guidance\nNot a book chapter.');
		assert.deepEqual(await readChapters(url), []);
		await writeFile(join(directory, 'page.md'), '---\ntitle: Page\nslug: page\n---\nBody.');
		await assert.rejects(readChapters(url), /provide a description/);
		await writeFile(join(directory, 'page.md'), source('../escape'));
		await assert.rejects(readChapters(url), /URL-safe slug/);
		await writeFile(join(directory, 'page.md'), source(''));
		await writeFile(join(directory, 'duplicate.md'), source('index'));
		await assert.rejects(readChapters(url), /duplicate Markdown path/);
	} finally {
		await rm(directory, { recursive: true, force: true });
	}
});

test('rewriting changes only destinations even with Unicode, tables, and linked images', () => {
	const body = [
		'😀 text [😀 next](/docs/next)',
		'| Link | Info |\n| --- | --- |\n| [a \\| b](/docs/next) | hello |\n| [filter](/docs/next?x=a\\|b) | query |',
		'[![img](/image.svg)](/docs/next)',
		'[label](</docs/next?x=1&y=2> "keep title")',
		'[parentheses](/asset\\(one\\).svg)',
	].join('\n\n');
	const output = createAgentDocs([chapter('current', body), chapter('next')]).get('/docs/current.md')!;
	assert.ok(
		output.endsWith(
			body
				.replaceAll('/docs/next', 'https://submilli.ai/docs/next.md')
				.replace('/image.svg', 'https://submilli.ai/image.svg')
				.replace('&y=2', '&amp;y=2')
				.replace('?x=a\\|b', '?x=a%7Cb')
				.replace('/asset\\(one\\).svg', 'https://submilli.ai/asset%28one%29.svg') + '\n',
		),
	);
});

test('autolinks to visible chapters use Markdown while external URLs stay unchanged', () => {
	const body =
		'<https://submilli.ai/docs/next?x=1&y=2>\n\nhttps://submilli.ai/docs/next?x=1&y=2\n\n<https://example.com>';
	const output = createAgentDocs([chapter('current', body), chapter('next')]).get('/docs/current.md')!;
	assert.ok(output.endsWith(body.replaceAll('/docs/next', '/docs/next.md') + '\n'));
});

function chapter(slug: string, body = 'Chapter text.'): Chapter {
	return { file: `${slug}.md`, slug, title: slug || 'Home', description: 'Summary.', order: 1, body };
}

function source(slug: string): string {
	return `---\ntitle: Page\nslug: "${slug}"\ndescription: Summary\n---\nBody.`;
}
