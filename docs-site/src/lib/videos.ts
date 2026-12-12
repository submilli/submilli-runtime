import registry from '../data/videos.json' with { type: 'json' };

export type Film = (typeof registry.films)[number];

export function publishedFilms(entries: readonly Film[] = registry.films): Film[] {
  return entries.filter((film) => film.status === 'published');
}

export function selectIntroduction(entries: readonly Film[] = publishedFilms()): Film | undefined {
  return entries.find((film) => film.id === 'code-execution-introduction');
}

export const films = publishedFilms();
export const introduction = selectIntroduction(films);

export function videoHeadingId(film: Pick<Film, 'id'>): string {
  return `video-${film.id}-title`;
}

export function embedUrl(film: Pick<Film, 'embedUrl'>): string {
  return film.embedUrl;
}

export function watchUrl(film: Pick<Film, 'watchUrl'>): string {
  return film.watchUrl;
}

export function renderVideoLibraryMarkdown(entries: readonly Film[] = films): string {
  if (!entries.length) {
    return 'No videos are currently published.';
  }
  const blocks = entries.map((film, index) => {
    const number = String(index + 1).padStart(2, '0');
    const lines = [
      `## ${number}. ${film.title}`,
      '',
      `- **Product:** Submilli Runtime`,
      `- **Summary:** ${film.description}`,
    ];
    if (film.canonicalPath) {
      const label = film.destination ? film.destination : film.canonicalPath;
      lines.push(`- **Documentation:** [${label}](${film.canonicalPath})`);
    }
    lines.push(`- **Watch:** ${watchUrl(film)}`);
    return lines.join('\n');
  });
  return [
    'Published Submilli Runtime walkthrough videos.',
    '',
    ...blocks.flatMap((block, index) => (index === 0 ? [block] : ['', block])),
  ].join('\n');
}
