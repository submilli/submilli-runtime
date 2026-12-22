import { select } from '@expressive-code/core/hast';
import { agentPromptAst } from '../lib/agent-prompts.mjs';
import { rewriteRuntimeUrlsInPrompt } from '../lib/product-routing.ts';

/**
 * Shared code-block affordances for the docs site.
 *
 * Input/output classification is deliberately conservative. Authors can always opt in
 * with `input`, `output`, or `type="input|output"` in the fence metadata.
 */

const commandPattern = /^(?:[$>]\s*)?(?:submilli|npm|pnpm|yarn|bun|cargo|git|curl|wget|mkdir|cd|cat|export|echo|node|docker|python|pip|deno|npx|touch|cp|mv|rm)\b/;
const outputPattern = /^(?:created|updated|deleted|checked|installed|removed|skipped|success|error:|warning:|[✓✗]|ts=\d{4}-\d{2}-\d{2}T|INFO\b)/i;

function explicitRole(codeBlock) {
	const options = codeBlock.metaOptions;
	const role = options.getString('type') ?? options.getString('role') ?? options.getString('io');
	if (role) {
		const normalized = role.toLowerCase();
		if (normalized === 'input' || normalized === 'output') return normalized;
	}
	if (options.getBoolean('input') === true) return 'input';
	if (options.getBoolean('output') === true) return 'output';
	return undefined;
}

/** @param {string} code @param {string} language @param {import('@expressive-code/core').MetaOptions} metaOptions */
export function classifyCodeBlock(code, language, metaOptions) {
	const explicit = explicitRole({ metaOptions });
	if (explicit) return explicit;

	const normalizedLanguage = language.toLowerCase();
	if (normalizedLanguage === 'input' || normalizedLanguage === 'output') return normalizedLanguage;
	// Heuristics are for the unannotated plaintext fences used by the quickstart.
	// Typed source and configuration blocks must remain neutral, even if a line
	// happens to begin with a word such as `export`.
	if (normalizedLanguage !== 'plaintext' && normalizedLanguage !== '') return undefined;

	const lines = code.split('\n').map((line) => line.trim()).filter(Boolean);
	if (!lines.length) return undefined;
	if (lines.every((line) => commandPattern.test(line))) return 'input';
	if (lines.every((line) => outputPattern.test(line))) return 'output';
	return undefined;
}

function addClass(element, className) {
	const classes = Array.isArray(element.properties?.className)
		? element.properties.className
		: [];
	if (!classes.includes(className)) classes.push(className);
	element.properties = { ...element.properties, className: classes };
}

// The generated CLI help aligns descriptions with spaces and sometimes
// hard-wraps them onto a second line. Keep those spaces in the DOM and let
// CSS reflow each option and its description together. The copy button uses
// Expressive Code's original payload.
function layoutHelp(frame, source) {
	const pre = frame.children.find(child => child.tagName === 'pre');
	const code = pre?.children.find(child => child.tagName === 'code');
	if (!code) return;
	addClass(pre, 'cli-help');
	const text = value => ({ type: 'text', value });
	const span = (name, ...children) => ({
		type: 'element', tagName: 'span', properties: { className: [name] }, children,
	});
	const lines = source.split('\n');
	const content = [];
	for (let i = 0; i < lines.length; i++) {
		if (i) content.push(text('\n'));
		const option = /^ {2,6}\S/.test(lines[i]);
		if (!option) {
			content.push(text(lines[i]));
			continue;
		}
		// A flag or command starts in the first six columns. Its help can
		// follow a gap on the same line or begin on the next, indented line.
		const split = lines[i].search(/(?<=\S) {2,}/);
		const label = split < 0 ? lines[i] : lines[i].slice(0, split);
		let description = lines[i].slice(label.length);
		while (/^ {7,}\S/.test(lines[i + 1] ?? '')) description += '\n' + lines[++i];
		content.push(span('cli-option', span('cli-name', text(label)), span('cli-description', text(description))));
	}
	code.children = content;
}

export function codeBlocks() {
	return {
		name: 'Submilli code-block affordances',
		hooks: {
			postprocessRenderedBlock({ codeBlock, renderData }) {
				const destination = codeBlock.metaOptions.getString('console');
				if (destination) {
					renderData.blockAst = agentPromptAst(codeBlock.code, destination, codeBlock.metaOptions.getString('summary'));
					return;
				}
				if (codeBlock.metaOptions.getBoolean('agent-prompt') === true) {
					renderData.blockAst = agentPromptAst(rewriteRuntimeUrlsInPrompt(codeBlock.code));
					return;
				}
				if (codeBlock.language === 'text' && /^Usage: submilli\b/m.test(codeBlock.code)
					&& codeBlock.metaOptions.getBoolean('wrap') === undefined) {
					layoutHelp(renderData.blockAst, codeBlock.code);
					return;
				}
				// Wrap a standalone URL at a path boundary. A workspace name like
				// pied-piper must stay together even where the hyphen would fit.
				if (codeBlock.language === 'text' && /^https?:\/\/\S+$/.test(codeBlock.code)) {
					const line = select('.code', renderData.blockAst);
					if (line) {
						line.children = codeBlock.code.split(/(?<=\/)(?!\/)/).map(value => ({
							type: 'element', tagName: 'span', properties: { className: ['url-segment'] },
							children: [{ type: 'text', value }],
						}));
					}
				}
				const role = classifyCodeBlock(codeBlock.code, codeBlock.language, codeBlock.metaOptions);
				if (!role) return;

				const frame = renderData.blockAst;
				addClass(frame, `sub-code-${role}`);
				// Keep the role available to screen readers without adding a title bar.
				const codeIndex = frame.children.findIndex((child) => child.type === 'element' && child.tagName === 'pre');
				if (codeIndex < 0) return;
				frame.children.splice(codeIndex, 0, {
					type: 'element', tagName: 'span',
					properties: { className: ['sub-code-role'] },
					children: [{ type: 'text', value: role === 'input' ? 'Command' : 'Output' }],
				});
			},
		},
	};
}
