// Loads the published Submilli documentation and answers search and read
// queries over it. The corpus comes from the same Markdown export that the docs
// site publishes for agents (`/docs/llms.txt` and one `.md` file per chapter),
// so this server never needs its own copy of the documentation.

export type Product = 'agents' | 'runtime';

export interface Chapter {
	title: string;
	description: string;
	product: Product;
	/** Path of the Markdown export, such as `/docs/agents/quickstart.md`. */
	markdownPath: string;
	/** Path of the HTML page, such as `/docs/agents/quickstart/`. */
	htmlPath: string;
	markdown: string;
	sections: Section[];
}

export interface Section {
	heading: string;
	anchor: string;
	depth: number;
	text: string;
}

export interface SearchHit {
	chapter: Chapter;
	section: Section;
	score: number;
	snippet: string;
}

export type Fetcher = (url: string, init?: { signal?: AbortSignal }) => Promise<Response>;

const PRODUCT_HEADINGS: Record<string, Product> = {
	'Submilli Agents': 'agents',
	'Submilli Runtime': 'runtime',
};

const CANONICAL_ORIGIN = 'https://submilli.ai';
/** Base for resolving references that name no site, such as `agents/quickstart`. */
const RELATIVE_BASE = 'https://relative.invalid';
// The two label alternatives never match the same character (a backslash
// always starts an escape), so matching takes linear time.
const INDEX_LINK = /^- \[((?:\\.|[^\]\\])+)\]\((\S+?\.md)\)(?::\s*(.*))?$/;
const FETCH_CONCURRENCY = 8;

/**
 * Reads `llms.txt` and every chapter it lists from `origin`. A chapter that
 * fails to load is reported through `onSkipped` and left out, so one broken
 * page never takes the whole corpus down. Fails only if the index fails or no
 * chapter loads.
 */
export async function loadCorpus(
	origin: string,
	fetcher: Fetcher,
	onSkipped: (path: string, error: unknown) => void = () => {},
	timeoutMs = 15_000,
): Promise<Chapter[]> {
	const base = new URL(origin);
	const index = await fetchText(new URL('/docs/llms.txt', base).href, fetcher, timeoutMs);
	const entries = parseIndex(index, base);
	if (entries.length === 0) throw new Error('The documentation index lists no chapters');

	const loaded: (Chapter | undefined)[] = new Array(entries.length);
	let next = 0;
	const worker = async () => {
		while (next < entries.length) {
			const position = next++;
			const entry = entries[position];
			try {
				const markdown = await fetchText(new URL(entry.markdownPath, base).href, fetcher, timeoutMs);
				loaded[position] = buildChapter(entry, markdown);
			} catch (error) {
				onSkipped(entry.markdownPath, error);
			}
		}
	};
	await Promise.all(Array.from({ length: Math.min(FETCH_CONCURRENCY, entries.length) }, worker));
	const chapters = loaded.filter((chapter): chapter is Chapter => chapter !== undefined);
	if (chapters.length === 0) throw new Error('No documentation chapter could be loaded');
	return chapters;
}

interface IndexEntry {
	title: string;
	description: string;
	product: Product;
	markdownPath: string;
}

/** Parses the chapter links in `llms.txt`. Links to other sites are ignored. */
export function parseIndex(index: string, base: URL): IndexEntry[] {
	const entries: IndexEntry[] = [];
	const seen = new Set<string>();
	let product: Product = 'agents';
	for (const line of index.split('\n')) {
		const heading = /^## (.+)$/.exec(line.trim());
		if (heading) {
			product = PRODUCT_HEADINGS[heading[1].trim()] ?? product;
			continue;
		}
		const link = INDEX_LINK.exec(line.trim());
		if (!link) continue;
		let url: URL;
		try {
			url = new URL(link[2], base);
		} catch {
			continue;
		}
		// A staging or local copy still lists canonical links; read them from `base`.
		if ((url.origin !== base.origin && url.origin !== CANONICAL_ORIGIN) || !url.pathname.startsWith('/docs/')) continue;
		if (seen.has(url.pathname)) continue;
		seen.add(url.pathname);
		entries.push({
			title: link[1].replace(/\\(.)/g, '$1'),
			description: (link[3] ?? '').trim(),
			product,
			markdownPath: url.pathname,
		});
	}
	return entries;
}

export function buildChapter(entry: IndexEntry, markdown: string): Chapter {
	return {
		...entry,
		htmlPath: htmlPathFor(entry.markdownPath),
		markdown,
		sections: splitSections(markdown, entry.title),
	};
}

/** `/docs/index.md` → `/docs/`, `/docs/agents/quickstart.md` → `/docs/agents/quickstart/`. */
export function htmlPathFor(markdownPath: string): string {
	const slug = markdownPath.replace(/^\/docs\//, '').replace(/\.md$/, '');
	return slug === 'index' ? '/docs/' : `/docs/${slug}/`;
}

/**
 * Splits a chapter at its `##` to `####` headings. Text before the first such
 * heading belongs to an introduction section named after the chapter. Lines in
 * fenced code blocks are never treated as headings.
 */
export function splitSections(markdown: string, title: string): Section[] {
	const sections: Section[] = [];
	const anchors = new Set<string>();
	let current: Section = { heading: title, anchor: '', depth: 1, text: '' };
	const lines: string[] = [];
	let fence: string | undefined;

	const flush = () => {
		current.text = lines.join('\n').trim();
		if (current.text || current.depth > 1) sections.push(current);
		lines.length = 0;
	};

	for (const line of stripExportHeader(markdown.replace(/\r\n?/g, '\n')).split('\n')) {
		if (fence === undefined) {
			// CommonMark: up to three spaces, and a backtick fence's info string has no backtick.
			const opening = /^ {0,3}(`{3,}(?=[^`]*$)|~{3,})/.exec(line);
			if (opening) fence = opening[1];
		} else {
			// A closing fence repeats the opening character at least as many times and has no info string.
			const closing = /^ {0,3}(`{3,}|~{3,})[ \t]*$/.exec(line);
			if (closing && closing[1][0] === fence[0] && closing[1].length >= fence.length) fence = undefined;
			lines.push(line);
			continue;
		}
		const heading = fence === undefined ? /^(#{2,4})\s+(.+?)\s*#*\s*$/.exec(line) : null;
		if (heading) {
			flush();
			const text = heading[2];
			current = { heading: text, anchor: uniqueAnchor(slugify(text), anchors), depth: heading[1].length, text: '' };
			continue;
		}
		lines.push(line);
	}
	flush();
	return sections;
}

/** The export starts each chapter with `# Title` and a `Source:` line, which repeat metadata. */
function stripExportHeader(markdown: string): string {
	return markdown.replace(/^# [^\n]*\n+(?:Source: [^\n]*\n+)?/, '');
}

/** GitHub-style heading anchors, which Starlight also uses. */
export function slugify(heading: string): string {
	return heading
		.replace(/`([^`]*)`/g, '$1')
		.replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
		.trim()
		.toLowerCase()
		.replace(/[^\p{Letter}\p{Number}\s_-]/gu, '')
		.replace(/\s/g, '-');
}

/** Matches github-slugger, which Starlight uses: `foo`, `foo-1`, `foo-2`, skipping taken names. */
function uniqueAnchor(anchor: string, seen: Set<string>): string {
	let candidate = anchor;
	for (let count = 1; seen.has(candidate); count++) candidate = `${anchor}-${count}`;
	seen.add(candidate);
	return candidate;
}

export function tokenize(text: string): string[] {
	return (text.toLowerCase().match(/[\p{Letter}\p{Number}_]+/gu) ?? []).filter((token) => token.length > 1);
}

const TITLE_BOOST = 3;
const HEADING_BOOST = 2;
const K1 = 1.2;
const B = 0.75;

/**
 * Ranks sections with BM25. Chapter titles and section headings count as
 * extra occurrences, so a query that names a page or heading finds it first.
 */
export class DocsIndex {
	readonly chapters: Chapter[];
	private readonly documents: { chapter: Chapter; section: Section; terms: Map<string, number>; length: number }[] = [];
	private readonly documentFrequency = new Map<string, number>();
	private readonly averageLength: number;
	private readonly origins: Set<string>;

	constructor(chapters: Chapter[], origin: string = CANONICAL_ORIGIN) {
		this.chapters = chapters;
		this.origins = new Set([new URL(origin).origin, CANONICAL_ORIGIN]);
		let totalLength = 0;
		for (const chapter of chapters) {
			const titleTokens = tokenize(chapter.title);
			for (const section of chapter.sections) {
				const terms = new Map<string, number>();
				const add = (tokens: string[], weight: number) => {
					for (const token of tokens) terms.set(token, (terms.get(token) ?? 0) + weight);
				};
				add(titleTokens, TITLE_BOOST);
				if (section.depth > 1) add(tokenize(section.heading), HEADING_BOOST);
				const body = tokenize(section.text);
				add(body, 1);
				for (const term of terms.keys()) this.documentFrequency.set(term, (this.documentFrequency.get(term) ?? 0) + 1);
				this.documents.push({ chapter, section, terms, length: body.length });
				totalLength += body.length;
			}
		}
		this.averageLength = this.documents.length ? totalLength / this.documents.length : 0;
	}

	search(query: string, options: { product?: Product; limit: number }): SearchHit[] {
		const queryTerms = [...new Set(tokenize(query))];
		if (queryTerms.length === 0) return [];
		const count = this.documents.length;
		const phrase = query.trim().toLowerCase();
		const hits: SearchHit[] = [];
		for (const document of this.documents) {
			if (options.product && document.chapter.product !== options.product) continue;
			let score = 0;
			for (const term of queryTerms) {
				const frequency = document.terms.get(term);
				if (!frequency) continue;
				const df = this.documentFrequency.get(term) ?? 0;
				const idf = Math.log(1 + (count - df + 0.5) / (df + 0.5));
				const norm = K1 * (1 - B + (B * document.length) / (this.averageLength || 1));
				score += (idf * frequency * (K1 + 1)) / (frequency + norm);
			}
			if (score === 0) continue;
			if (queryTerms.length > 1 && document.section.text.toLowerCase().includes(phrase)) score *= 1.5;
			hits.push({ chapter: document.chapter, section: document.section, score, snippet: snippet(document.section.text, queryTerms) });
		}
		hits.sort((left, right) => right.score - left.score);
		return hits.slice(0, options.limit);
	}

	/**
	 * Finds a chapter by a docs URL on the docs origin, a path with or without
	 * `.md`, or a slug such as `agents/quickstart`. Returns the anchor, in
	 * lower case, when the reference has one.
	 */
	find(reference: string): { chapter: Chapter; anchor?: string } | undefined {
		const trimmed = reference.trim();
		if (!trimmed) return undefined;
		let url: URL;
		try {
			url = new URL(trimmed, `${RELATIVE_BASE}/`);
		} catch {
			return undefined;
		}
		const relative = url.origin === RELATIVE_BASE;
		if (!relative && !this.origins.has(url.origin)) return undefined;
		let path = url.pathname.replace(/\/+$/, '').replace(/\.md$/, '');
		const underDocs = path === '/docs' || path.startsWith('/docs/');
		// A site URL outside /docs is another page of the site, not a docs page.
		if (!underDocs && !relative && path !== '') return undefined;
		if (!underDocs) path = `/docs${path}`;
		if (path === '/docs' || path === '/docs/index') path = '/docs/index';
		const chapter = this.chapters.find((candidate) => candidate.markdownPath === `${path}.md`);
		if (!chapter) return undefined;
		const anchor = decodeAnchor(url.hash.slice(1)).toLowerCase();
		return { chapter, anchor: anchor || undefined };
	}
}

function decodeAnchor(anchor: string): string {
	try {
		return decodeURIComponent(anchor);
	} catch {
		return anchor;
	}
}

/** Returns a section and its subsections, so a `##` anchor includes its `###` parts. */
export function sectionMarkdown(chapter: Chapter, anchor: string): string | undefined {
	const start = chapter.sections.findIndex((section) => section.anchor === anchor);
	if (start === -1) return undefined;
	const first = chapter.sections[start];
	const parts = [`${'#'.repeat(first.depth)} ${first.heading}\n\n${first.text}`];
	for (const section of chapter.sections.slice(start + 1)) {
		if (section.depth <= first.depth) break;
		parts.push(`${'#'.repeat(section.depth)} ${section.heading}\n\n${section.text}`);
	}
	return parts.join('\n\n').trim();
}

const SNIPPET_LENGTH = 240;

function snippet(text: string, terms: string[]): string {
	const flat = text.replace(/\s+/g, ' ').trim();
	const lower = flat.toLowerCase();
	let position = -1;
	for (const term of terms) {
		const found = lower.indexOf(term);
		if (found !== -1 && (position === -1 || found < position)) position = found;
	}
	const start = Math.max(0, position - 60);
	const end = Math.min(flat.length, start + SNIPPET_LENGTH);
	return `${start > 0 ? '…' : ''}${flat.slice(start, end)}${end < flat.length ? '…' : ''}`;
}

async function fetchText(url: string, fetcher: Fetcher, timeoutMs: number): Promise<string> {
	const response = await fetcher(url, { signal: AbortSignal.timeout(timeoutMs) });
	if (!response.ok) throw new Error(`GET ${url} returned ${response.status}`);
	return response.text();
}
