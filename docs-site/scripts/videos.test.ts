import test from 'node:test';
import assert from 'node:assert/strict';
import { access } from 'node:fs/promises';
import {
  films,
  introduction,
  publishedFilms,
  renderVideoLibraryMarkdown,
  selectIntroduction,
} from '../src/lib/videos.ts';
import { buildLegacyRedirectRoutes } from '../src/lib/legacy-docs.ts';
import registry from '../src/data/videos.json' with { type: 'json' };
import { readChapters } from '../src/lib/agent-docs.ts';

test('the independent series has stable embeds, watch URLs, and book destinations', async () => {
  const expectedPublished = registry.films.filter((film) => film.status === 'published');
  assert.deepEqual(
    films.map((film) => film.id),
    expectedPublished.map((film) => film.id),
  );
  for (const film of films) {
    assert.equal(film.status, 'published');
    assert.match(film.embedUrl, /^https:\/\/submilli-videos\.onrender\.com\/embed\/[a-z-]+\/$/);
    assert.match(film.watchUrl, /^https:\/\/submilli-videos\.onrender\.com\/watch\/[a-z-]+\/$/);
    assert.ok(!/releases|\.mp4|\.vtt|publishedVersion|sha256/.test(JSON.stringify(film)));
    assert.ok(film.canonicalPath?.startsWith('/docs/'));
    assert.notEqual(
      film.canonicalPath?.split('#')[0],
      '/docs/videos/',
      `${film.id} canonicalPath must point to a real documentation chapter rather than self-linking /docs/videos/`,
    );
  }
  const chapters = await readChapters();
  for (const film of films) {
    assert.ok(
      chapters.some((chapter) => `/docs/${chapter.slug}/` === film.canonicalPath?.split('#')[0]),
      `${film.id} book destination`,
    );
  }
  if (introduction) {
    assert.equal(introduction.id, 'code-execution-introduction');
    assert.equal(introduction.embedUrl, 'https://submilli-videos.onrender.com/embed/why-code/');
    assert.equal(introduction.watchUrl, 'https://submilli-videos.onrender.com/watch/why-code/');
  }
  await assert.rejects(access(new URL('../public/videos', import.meta.url)));
});

test('hiding any single film (including when introduction is already hidden) succeeds cleanly without throwing', () => {
  const scenarios = [
    { name: 'default registry', base: registry.films },
    {
      name: 'introduction already hidden',
      base: registry.films.map((film) =>
        film.id === 'code-execution-introduction' ? { ...film, status: 'hidden' } : film,
      ),
    },
  ];

  for (const scenario of scenarios) {
    for (const target of scenario.base) {
      const mutated = scenario.base.map((film) =>
        film.id === target.id ? { ...film, status: 'hidden' } : film,
      );
      const visible = publishedFilms(mutated);
      assert.equal(
        visible.some((film) => film.id === target.id),
        false,
        `${scenario.name}: ${target.id} is excluded when hidden`,
      );
      assert.equal(
        visible.length,
        scenario.base.filter((f) => f.status === 'published' && f.id !== target.id).length,
      );

      const expectedIntro = mutated.find(
        (film) => film.id === 'code-execution-introduction' && film.status === 'published',
      );
      const intro = selectIntroduction(visible);
      assert.equal(intro?.id, expectedIntro?.id, `${scenario.name}: expected intro matches mutated registry`);

      const redirects = buildLegacyRedirectRoutes(intro);
      assert.equal(
        redirects['/videos/code-execution-introduction'],
        intro ? '/docs/runtime/why/#video-code-execution-introduction' : '/docs/runtime/why/',
        `${scenario.name}: legacy redirect guards introduction anchor`,
      );

      const markdown = renderVideoLibraryMarkdown(visible);
      assert.equal(
        markdown.includes(target.watchUrl),
        false,
        `${scenario.name}: hidden film ${target.id} watch URL omitted from Markdown`,
      );
      assert.equal(
        markdown.includes('/embed/'),
        false,
        `${scenario.name}: Markdown library uses watch URLs rather than embed URLs`,
      );
      for (const film of visible) {
        assert.ok(markdown.includes(film.title), `${scenario.name}: ${film.id} title present`);
        assert.ok(markdown.includes(film.watchUrl), `${scenario.name}: ${film.id} watch URL present`);
      }
    }
  }
});
