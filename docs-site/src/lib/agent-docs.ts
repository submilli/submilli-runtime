import { readdir, readFile } from 'node:fs/promises';
import { parseFrontmatter } from 'astro/markdown';
import { parse, postprocess, preprocess } from 'micromark';
import { gfm } from 'micromark-extension-gfm';
import { decodeString } from 'micromark-util-decode-string';
import {
	type DocsProduct,
	productLabel,
	productForSlug,
	rewriteRuntimeDocsHref,
	runtimeSlugFromSource,
} from './product-routing.ts';
import { renderVideoLibraryMarkdown } from './videos.ts';

export const DOCS_ORIGIN = 'https://submilli.ai';
export const DOCS_INDEX = '/docs/llms.txt';
export const docsAgentsDirectory = new URL('../../../docs-agents/', import.meta.url);
export const docsRuntimeDirectory = new URL('../../../docs/', import.meta.url);

export interface Chapter {
	file: string;
	slug: string;
	title: string;
	description: string;
	order: number;
	body: string;
	product?: DocsProduct;
}

export function markdownPath(slug: string): string {
	return `/docs/${slug || 'index'}.md`;
}

async function readDirectoryChapters(
	directory: URL,
	options: { product?: DocsProduct; mapSlug?: (slug: string) => string; filePrefix?: string } = {},
): Promise<Chapter[]> {
	const files = (await readdir(directory, { recursive: true }))
		.filter((file) => file.endsWith('.md') && file !== 'WRITING.md')
		.sort();
	const chapters: Chapter[] = [];
	for (const file of files) {
		const source = await readFile(new URL(file, directory), 'utf8');
		const { frontmatter: data, content } = parseFrontmatter(source);
		if (data.sidebar?.hidden === true) continue;
		if (
			typeof data.slug !== 'string' ||
			(data.slug !== '' && !/^[a-z0-9-]+(?:\/[a-z0-9-]+)*$/.test(data.slug))
		) {
			throw new Error(`${file}: provide a URL-safe slug for the Markdown export`);
		}
		const slug = options.mapSlug ? options.mapSlug(data.slug) : data.slug;
		const rawBody = content.replace(/^<!-- \/?generated:[a-z-]+ -->\n/gm, '').trim();
		const body = slug === 'videos' ? renderVideoLibraryMarkdown() : rawBody;
		chapters.push({
			file: options.filePrefix ? `${options.filePrefix}${file}` : file,
			slug,
			product: options.product ?? productForSlug(slug),
			title: requiredText(data.title, file, 'title'),
			description: requiredText(data.description, file, 'description'),
			order: data.sidebar?.order ?? Number.POSITIVE_INFINITY,
			body,
		});
	}
	return chapters;
}

export async function readChapters(directory?: URL): Promise<Chapter[]> {
	const chapters = directory
		? await readDirectoryChapters(directory)
		: [
				...(await readDirectoryChapters(docsAgentsDirectory, {
					product: 'agents',
					filePrefix: 'docs-agents/',
				})),
				...(await readDirectoryChapters(docsRuntimeDirectory, {
					product: 'runtime',
					mapSlug: runtimeSlugFromSource,
					filePrefix: 'docs/',
				})),
			];

	const paths = new Set<string>();
	for (const chapter of chapters) {
		const path = markdownPath(chapter.slug);
		if (paths.has(path)) throw new Error(`${chapter.file}: duplicate Markdown path ${path}`);
		paths.add(path);
	}
	return chapters.sort(compareChapters);
}

export function createAgentDocs(chapters: Chapter[]): Map<string, string> {
	const outputs = new Map<string, string>();
	const visiblePaths = new Set(chapters.map((chapter) => htmlPath(chapter.slug)));
	const sections: Record<DocsProduct, string[]> = { agents: [], runtime: [] };
	for (const chapter of chapters) {
		const url = DOCS_ORIGIN + markdownPath(chapter.slug);
		const body = rewriteLinks(chapter.body, chapter.slug, visiblePaths);
		const markdown = `# ${chapter.title}\n\nSource: ${url}\n\n${body}\n`;
		outputs.set(markdownPath(chapter.slug), markdown);
		sections[chapter.product ?? productForSlug(chapter.slug)].push(markdown);
	}

	const formatLink = (chapter: Chapter) =>
		`- [${escapeLabel(chapter.title)}](${DOCS_ORIGIN}${markdownPath(chapter.slug)}): ${chapter.description}`;

	const agentsChapters = chapters.filter((chapter) => (chapter.product ?? productForSlug(chapter.slug)) === 'agents');
	const runtimeChapters = chapters.filter((chapter) => (chapter.product ?? productForSlug(chapter.slug)) === 'runtime');

	const indexLines = [
		'# Submilli documentation',
		'',
		'> Documentation for Submilli Agents and open-source Submilli Runtime.',
		'',
		'Fetch the relevant Markdown chapters below. For the complete documentation in one fetch, use',
		`[the complete documentation](${DOCS_ORIGIN}/docs/llms-full.txt).`,
		'',
	];

	if (agentsChapters.length > 0 && runtimeChapters.length > 0) {
		const descriptions = {
			agents: 'Run business agents that learn from completed work under your permission rules. Submilli hosts your workspace by default. Pay as you go (free to try). Enterprise has a $5,000/month minimum, metered by compute, with optional BYOC, self-hosted code execution and model-free agents (see https://submilli.ai/pricing/).',
			runtime: 'Self-host the open-source Apache-2.0 runtime with your own agent framework. It does not include the learning loop.',
		};
		for (const product of ['agents', 'runtime'] as const) {
			const label = productLabel(product);
			const group = product === 'agents' ? agentsChapters : runtimeChapters;
			indexLines.push(`## ${label}`, '', descriptions[product], '', ...group.map(formatLink), '');
			// The overview already has the product heading. Reuse it when present.
			if (!sections[product][0].startsWith(`# ${label}\n`)) {
				sections[product].unshift(`# ${label}\n`);
			}
		}
	} else {
		indexLines.push('## Chapters', '', ...chapters.map(formatLink), '');
	}

	outputs.set(DOCS_INDEX, indexLines.join('\n'));
	outputs.set('/docs/llms-full.txt', [...sections.agents, ...sections.runtime].join('\n---\n\n'));
	return outputs;
}

function requiredText(value: unknown, file: string, field: string): string {
	if (typeof value !== 'string' || !value.trim()) {
		throw new Error(`${file}: provide a ${field} for the documentation index`);
	}
	return value.trim().replace(/\s+/g, ' ');
}

function chapterGroup(file: string): string {
	const stripped = file.replace(/^(?:docs-agents|docs)\//, '');
	return stripped.split('/')[0];
}

function compareChapters(left: Chapter, right: Chapter): number {
	const leftProduct = left.product ?? productForSlug(left.slug);
	const rightProduct = right.product ?? productForSlug(right.slug);
	if (leftProduct !== rightProduct) return leftProduct === 'agents' ? -1 : 1;

	if (left.slug === '') return -1;
	if (right.slug === '') return 1;
	if (left.slug === 'runtime') return -1;
	if (right.slug === 'runtime') return 1;
	if (left.slug === 'videos') return 1;
	if (right.slug === 'videos') return -1;

	const groupOrder = chapterGroup(left.file).localeCompare(chapterGroup(right.file));
	return groupOrder || left.order - right.order || left.file.localeCompare(right.file);
}

function htmlPath(slug: string): string {
	return `/docs${slug ? `/${slug}` : ''}`;
}

function escapeLabel(value: string): string {
	return value.replace(/[\\[\]]/g, '\\$&');
}

// Destination tokens let us preserve labels, table escaping, code, and callouts verbatim.
function rewriteLinks(body: string, slug: string, visiblePaths: Set<string>): string {
	const parser = parse({ extensions: [gfm()] });
	const events = postprocess(parser.document().write(preprocess()(body, 'utf8', true)));
	const replacements: { start: number; end: number; text: string }[] = [];
	let imageDepth = 0;
	for (const [event, token] of events) {
		if (token.type === 'image') imageDepth += event === 'enter' ? 1 : -1;
		const isAutolink = ['autolinkProtocol', 'literalAutolinkHttp'].includes(token.type);
		if (
			event !== 'enter' ||
			(!isAutolink &&
				token.type !== 'resourceDestinationString' &&
				token.type !== 'definitionDestinationString')
		) {
			continue;
		}
		const start = token.start.offset;
		const end = token.end.offset;
		const raw = body.slice(start, end);
		const original = isAutolink ? raw : decodeString(raw);
		const target = resolveLink(original, slug, visiblePaths, imageDepth > 0);
		if (target !== original) {
			// Keep the destination valid in both bare and angle-bracket Markdown links.
			const escaped = target.replace(
				/[()<>\\|]/g,
				(character) => `%${character.charCodeAt(0).toString(16).toUpperCase()}`,
			);
			// Autolinks treat character references literally, unlike link destinations.
			replacements.push({
				start,
				end,
				text: isAutolink ? escaped : escaped.replace(/&/g, '&amp;'),
			});
		}
	}
	for (const { start, end, text } of replacements.sort((a, b) => b.start - a.start)) {
		body = body.slice(0, start) + text + body.slice(end);
	}
	return body;
}

function resolveLink(link: string, slug: string, visiblePaths: Set<string>, isImage: boolean): string {
	const candidate = isImage ? link : rewriteRuntimeDocsHref(link);
	const url = URL.parse(candidate, DOCS_ORIGIN + htmlPath(slug));
	if (!url) return link;
	if (/^[a-z][a-z0-9+.-]*:/i.test(candidate) && url.origin !== DOCS_ORIGIN) return link;
	const path = url.pathname.replace(/\/$/, '');
	if (!isImage && url.origin === DOCS_ORIGIN && visiblePaths.has(path)) {
		url.pathname = markdownPath(path.slice('/docs'.length).replace(/^\//, ''));
	}
	return url.href;
}
