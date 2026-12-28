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
const INDEX_LINK = /^- \[((?:\\.|[^\]])+)\]\((\S+?\.md)\)(?::\s*(.*))?$/;
const FETCH_CONCURRENCY = 8;

/** Reads `llms.txt` and every chapter it lists from `origin`. */
export async function loadCorpus(origin: string, fetcher: Fetcher, timeoutMs = 15_000): Promise<Chapter[]> {
	const base = new URL(origin);
	const index = await fetchText(new URL('/docs/llms.txt', base).href, fetcher, timeoutMs);
	const entries = parseIndex(index, base);
	if (entries.length === 0) throw new Error('The documentation index lists no chapters');

	const chapters: Chapter[] = new Array(entries.length);
	let next = 0;
	const worker = async () => {
		while (next < entries.length) {
			const position = next++;
			const entry = entries[position];
			const markdown = await fetchText(new URL(entry.markdownPath, base).href, fetcher, timeoutMs);
			chapters[position] = buildChapter(entry, markdown);
		}
	};
	await Promise.all(Array.from({ length: Math.min(FETCH_CONCURRENCY, entries.length) }, worker));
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
	const anchors = new Map<string, number>();
	let current: Section = { heading: title, anchor: '', depth: 1, text: '' };
	const lines: string[] = [];
	let fence: string | undefined;

	const flush = () => {
		current.text = lines.join('\n').trim();
		if (current.text || current.depth > 1) sections.push(current);
		lines.length = 0;
	};

	for (const line of markdown.split('\n')) {
		const fenceMatch = /^\s{0,3}(`{3,}|~{3,})/.exec(line);
		if (fenceMatch) {
			if (fence === undefined) fence = fenceMatch[1][0].repeat(fenceMatch[1].length);
			else if (fenceMatch[1].startsWith(fence)) fence = undefined;
		}
		const heading = fence === undefined ? /^(#{2,4})\s+(.+?)\s*#*\s*$/.exec(line) : null;
		if (heading) {
			flush();
			const text = heading[2];
			current = { heading: text, anchor: uniqueAnchor(slugify(text), anchors), depth: heading[1].length, text: '' };
			continue;
		}
		// The export starts with `# Title` and a `Source:` line. Both repeat metadata.
		if (sections.length === 0 && current.depth === 1 && (/^# /.test(line) || /^Source: /.test(line))) continue;
		lines.push(line);
	}
	flush();
	return sections;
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

function uniqueAnchor(anchor: string, seen: Map<string, number>): string {
	const count = seen.get(anchor) ?? 0;
	seen.set(anchor, count + 1);
	return count === 0 ? anchor : `${anchor}-${count}`;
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

	constructor(chapters: Chapter[]) {
		this.chapters = chapters;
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

	search(query: string, options: { product?: Product; limit?: number } = {}): SearchHit[] {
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
		return hits.slice(0, options.limit ?? 5);
	}

	/**
	 * Finds a chapter by a docs URL, a path with or without `.md`, or a slug
	 * such as `agents/quickstart`. Returns the anchor when the reference has one.
	 */
	find(reference: string): { chapter: Chapter; anchor?: string } | undefined {
		const trimmed = reference.trim();
		if (!trimmed) return undefined;
		let path: string;
		let anchor: string | undefined;
		try {
			const url = new URL(trimmed, 'https://docs.invalid');
			path = url.pathname;
			anchor = url.hash ? decodeURIComponent(url.hash.slice(1)) : undefined;
		} catch {
			return undefined;
		}
		path = path.replace(/\/+$/, '').replace(/\.md$/, '');
		if (!path.startsWith('/docs')) path = `/docs${path.startsWith('/') ? '' : '/'}${path}`;
		if (path === '/docs') path = '/docs/index';
		const markdownPath = `${path}.md`;
		const chapter = this.chapters.find((candidate) => candidate.markdownPath === markdownPath);
		return chapter ? { chapter, anchor: anchor || undefined } : undefined;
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
