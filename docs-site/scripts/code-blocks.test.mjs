import assert from 'node:assert/strict';
import test from 'node:test';
import { toHtml } from 'hast-util-to-html';
import { ExpressiveCode, ExpressiveCodeBlock } from 'expressive-code';
import { classifyCodeBlock, codeBlocks } from '../src/plugins/code-blocks.mjs';

function metadata(source = '') {
	return new ExpressiveCodeBlock({ code: '', language: 'plaintext', meta: source }).metaOptions;
}

test('recognizes conservative bare command and output blocks', () => {
	assert.equal(classifyCodeBlock('submilli build init @pied-piper/billing package', 'plaintext', metadata()), 'input');
	assert.equal(classifyCodeBlock('created .../quickstart/submilli.toml\ncreated .../quickstart/package/src/lib.ts', 'plaintext', metadata()), 'output');
});

test('honors explicit metadata and leaves unknown code neutral', () => {
	assert.equal(classifyCodeBlock('{"ok":true}', 'json', metadata('type="output"')), 'output');
	assert.equal(classifyCodeBlock('{"ok":true}', 'json', metadata()), undefined);
	assert.equal(classifyCodeBlock('const value = 1;', 'typescript', metadata()), undefined);
	assert.equal(classifyCodeBlock('export const value = 1;', 'typescript', metadata()), undefined);
});

test('keeps roles accessible without adding headers or changing the copy payload', async () => {
	const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
	const { renderedGroupAst } = await engine.render({
		code: 'submilli build init @pied-piper/billing package',
		language: 'plaintext',
	});
	const html = toHtml(renderedGroupAst);
	assert.match(html, /class="frame sub-code-input/);
	assert.match(html, /<span class="sub-code-role">Command<\/span>/);
	assert.match(html, /<figcaption class="header"><\/figcaption><span class="sub-code-role">Command<\/span><pre/);
	assert.match(html, /data-code="submilli build init @pied-piper\/billing package"/);

	const titled = await engine.render({
		code: 'created ...\/quickstart\/submilli.toml',
		language: 'plaintext',
		meta: 'title="result"',
	});
	const titledHtml = toHtml(titled.renderedGroupAst);
	assert.match(titledHtml, /class="frame [^\"]*sub-code-output[^\"]*"/);
	assert.match(titledHtml, /sub-code-role">Output<\/span>/);
	assert.match(titledHtml, /title[^>]*>result<\/div>|title[^>]*>result<\/span>/);
});

test('agent prompts share ordered launch controls and an exact escaped payload', async () => {
  const prompt = 'Use a & b\nKeep "quotes", `code`, café, and </textarea><script>alert(1)</script>.';
  const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
  const { renderedGroupAst } = await engine.render({code: prompt, language: 'text', meta: 'agent-prompt'});
  const html = toHtml(renderedGroupAst);
  const { selectAll } = await import('@expressive-code/core/hast');
  const links = selectAll('.agent-prompt-launch', renderedGroupAst);
  assert.deepEqual(links.map(link => link.properties.ariaLabel), ['Open in Codex', 'Open in Claude Code', 'Open in Cursor']);
  assert.deepEqual(links.map(link => {
    const url = new URL(link.properties.href);
    return url.searchParams.get('prompt') ?? url.searchParams.get('q') ?? url.searchParams.get('text');
  }), [prompt, prompt, prompt]);
  assert.equal(selectAll('textarea', renderedGroupAst)[0].children[0].value, prompt);
  assert.equal(selectAll('details', renderedGroupAst).length, 1);
  assert.equal(selectAll('script', renderedGroupAst).length, 0);
  assert.equal(selectAll('[data-copy-prompt]', renderedGroupAst).length, 1);
  assert.doesNotMatch(html, /class="copy"/); // no second Expressive Code copy button
});

test('ordinary text is not offered to agents and oversized prompts remain copyable', async () => {
  const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
  const normal = await engine.render({code: 'A sample tool result', language: 'text'});
  assert.doesNotMatch(toHtml(normal.renderedGroupAst), /data-agent-prompt/);
  const long = await engine.render({code: 'é'.repeat(3000), language: 'text', meta: 'agent-prompt'});
  const { selectAll } = await import('@expressive-code/core/hast');
  assert.equal(selectAll('.agent-prompt-launch[href]', long.renderedGroupAst).length, 0);
  assert.equal(selectAll('[aria-disabled="true"]', long.renderedGroupAst).length, 3);
  assert.equal(selectAll('textarea', long.renderedGroupAst)[0].children[0].value, 'é'.repeat(3000));
});

test('setup source URL follows the viewed page without query, fragment, or other URL changes', async () => {
  const { promptForPage, agents, promptLink } = await import('../src/lib/agent-prompt-context.mjs');
  const canonical = 'https://submilli.ai/docs/how-to/connect-deepagents/';
  const prompt = `Read ${canonical} as the source.\nKeep ${canonical}extra ${canonical}?original=1 https://submilli.ai/docs/install/`;
  assert.equal(promptForPage(prompt, canonical, `${canonical}?analytics=off#setup`), prompt);
  assert.equal(promptForPage(prompt, canonical, 'file:///tmp/page.html'), prompt);
  const actual = promptForPage(prompt, canonical, 'http://127.0.0.1:14321/docs/how-to/connect-deepagents/?private=value#setup');
  const expected = prompt.replace(`Read ${canonical}`, 'Read http://127.0.0.1:14321/docs/how-to/connect-deepagents/');
  assert.equal(actual, expected);
  for (const agent of agents) {
    const url = new URL(promptLink(agent, actual));
    assert.equal(url.searchParams.get('prompt') ?? url.searchParams.get('q') ?? url.searchParams.get('text'), expected);
  }
});

test('wraps CLI help while preserving the original copy payload and explicit options', async () => {
	const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
	const code = 'Usage: submilli server trust\n  add  Register a public key\n       for the server';
	async function render(language, meta = '') {
		const { renderedGroupAst } = await engine.render({ code, language, meta });
		return toHtml(renderedGroupAst);
	}
	const help = await render('text');
	const plain = await render('text', 'wrap=false');
	assert.match(help, /<pre [^>]*class="cli-help"/);
	assert.doesNotMatch(plain, /<pre [^>]*class="cli-help"/);
	assert.doesNotMatch(await render('bash'), /<pre [^>]*class="cli-help"/);
	const payload = (html) => html.match(/data-code="([^"]+)"/)[1];
	assert.equal(payload(help), payload(plain));
	assert.match(help, /class="cli-name">  add<\/span>/);
	assert.match(help, /class="cli-description">  Register a public key\n       for the server<\/span>/);
});

test('standalone URL wraps at slashes and copies as one address', async () => {
	const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
	const code = 'https://agents.submilli.ai/w/pied-piper/';
	const { renderedGroupAst } = await engine.render({ code, language: 'text' });
	const { selectAll } = await import('@expressive-code/core/hast');
	const parts = selectAll('.url-segment', renderedGroupAst).map(node => node.children[0].value);
	assert.equal(parts.join(''), code);
	assert.equal(parts.at(-1), 'pied-piper/');
	assert.ok(toHtml(renderedGroupAst).includes('data-code="' + code + '"'));
});

test('a Console prompt is visible, copyable verbatim and stays in the workspace', async () => {
  const { selectAll } = await import('@expressive-code/core/hast');
  const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
  const code = 'Create billing-helper.\nOnly allow host == "status.pied-piper.example".';
  const { renderedGroupAst: block } = await engine.render({ code, language: 'text', meta: 'console="Submilli assistant"' });
  assert.equal(selectAll('.agent-prompt-label', block)[0].children[0].value, 'Submilli assistant');
  assert.equal(selectAll('.agent-prompt-readable', block).length, 1);
  assert.equal(selectAll('[data-copy-prompt]', block).length, 1);
  assert.equal(selectAll('textarea', block)[0].children[0].value, code);
  assert.equal(selectAll('a, details', block).length, 0);
});

test('a summarized Console prompt discloses and copies the complete settings', async () => {
  const { selectAll } = await import('@expressive-code/core/hast');
  const engine = new ExpressiveCode({ plugins: [codeBlocks()] });
  const code = 'Create the agent.\nUse {"default":"deny","main":[]}';
  const { renderedGroupAst: block } = await engine.render({ code, language: 'text', meta: 'console="Assistant" summary="Review a draft agent."' });
  assert.equal(selectAll('.console-prompt-summary', block)[0].children[0].value, 'Review a draft agent.');
  assert.equal(selectAll('details .agent-prompt-readable', block)[0].children[0].value, code);
  assert.equal(selectAll('textarea', block)[0].children[0].value, code);
  assert.equal(selectAll('[data-copy-prompt]', block).length, 1);
});
