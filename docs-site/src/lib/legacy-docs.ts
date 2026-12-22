import { introduction, type Film } from "./videos.ts";

// Pre-existing Submilli Runtime chapter slugs that moved under /docs/runtime/*
// when /docs/ became the unified two-product documentation entry point.
export const movedRuntimeSlugs = [
	"why",
	"install",
	"quickstart",
	"blueprints",
	"packages",
	"server",
	"application",
	"blueprints/start-a-blueprint",
	"blueprints/http-and-credentials",
	"blueprints/keep-files-and-state",
	"blueprints/allow-git",
	"blueprints/allow-model-calls",
	"blueprints/add-an-mcp-server",
	"packages/start-a-project",
	"packages/export-a-function",
	"packages/document-the-package",
	"packages/add-a-dependency",
	"packages/write-tests",
	"packages/publish-a-package",
	"packages/review-package-security",
	"server/run-the-server",
	"server/connect-the-cli",
	"server/register-a-blueprint",
	"server/set-limits",
	"server/deploy-on-linux",
	"server/deploy-with-compose",
	"server/deploy-on-kubernetes",
	"server/install-private-packages",
	"server/mount-a-shared-volume",
	"tutorials/diagnose-a-denial",
	"tutorials/verify-a-package-in-ci",
	"tutorials/manage-blueprints-in-git",
	"tutorials/add-the-github-mcp-server",
	"tutorials/connect-mastra",
	"tutorials/connect-deepagents",
	"tutorials/connect-openai-agents",
	"tutorials/connect-claude-agent-sdk",
	"tutorials/connect-vercel-ai-sdk",
	"tutorials/connect-a-harness",
	"tutorials/craft-a-blueprint",
	"tutorials/build-a-package",
	"reference/audit-trail",
	"reference/blueprint-file",
	"reference/built-ins",
	"reference/cli",
	"reference/curated-packages",
	"reference/errors-and-limits",
	"reference/filter-language",
	"reference/http-api",
	"reference/language",
	"reference/mcp-servers",
	"reference/package-configuration",
	"reference/package-manifest",
	"reference/permissions",
	"reference/run-recovery",
	"reference/security-review",
	"reference/server-settings",
	"reference/standard-library",
	"reference/usage-data",
] as const;

export const movedRuntimeRoutes: Record<string, string> = Object.fromEntries(
	movedRuntimeSlugs.map((slug) => [`/${slug}`, `/docs/runtime/${slug}/`]),
);

// Retired book URLs and their current single-hop destinations.
export const retiredBookRoutes: Record<string, string> = {
	"/concepts/execution-model": "/docs/runtime/why/",
	"/introduction": "/docs/runtime/why/",
	"/how-submilli-works": "/docs/runtime/blueprints/",
	"/cli": "/docs/runtime/reference/cli/",
	"/curated-packages": "/docs/runtime/reference/curated-packages/",
	"/deploying": "/docs/runtime/server/deploy-on-linux/",
	"/editor-setup": "/docs/runtime/install/",
	"/skill": "/docs/runtime/install/",
	"/governance": "/docs/runtime/reference/audit-trail/",
	"/harness": "/docs/runtime/tutorials/connect-a-harness/",
	"/mcp-servers": "/docs/runtime/blueprints/add-an-mcp-server/",
	"/package-anatomy": "/docs/runtime/packages/start-a-project/",
	"/permissions": "/docs/runtime/reference/permissions/",
	"/resource-limits": "/docs/runtime/server/set-limits/",
	"/server-mcp": "/docs/runtime/reference/mcp-servers/",
	"/standard-library": "/docs/runtime/reference/standard-library/",
	"/testing-packages": "/docs/runtime/packages/write-tests/",
	"/the-language": "/docs/runtime/reference/language/",
	"/tutorials/use-the-http-api": "/docs/runtime/tutorials/connect-vercel-ai-sdk/",
};

// All legacy chapter URLs that get both single-hop HTML redirects and Markdown aliases.
export const legacyDocsRoutes: Record<string, string> = {
	"/agents/overview": "/docs/",
	...retiredBookRoutes,
	...movedRuntimeRoutes,
};

// Redirects whose targets are anchors or the docs root, so they have no separate Markdown alias.
// Guard the introduction video anchor when the introduction film is hidden in an emergency.
export function buildLegacyRedirectRoutes(
	intro: Pick<Film, "id"> | undefined,
): Record<string, string> {
	return {
		"/videos/code-execution-introduction": intro
			? "/docs/runtime/why/#video-code-execution-introduction"
			: "/docs/runtime/why/",
		"/agents": "/docs/",
	};
}

export const legacyRedirectRoutes: Record<string, string> = buildLegacyRedirectRoutes(introduction);

// Bookmarks from earlier versions of the Agents overview.
const concepts = '/docs/agents/reference/concepts/';
const tutorial = '/docs/agents/first-agent/';
export const agentBookmarks: Record<string, string> = {
	'start-with': concepts + '#spaces-and-declarative-yaml',
	'what-ships-in-v0154-and-what-is-planned': concepts + '#what-ships-and-what-is-planned',
	'next-steps': tutorial + '#put-the-agent-to-work',
};
for (const id of [
	'inside-a-workspace', 'spaces-and-declarative-yaml', 'console-space-map-and-session-review',
	'channels-and-triggers', 'the-learning-loop', 'isolation-permissions-and-secrets',
	'submilli-agents-vs-open-source-submilli-runtime', 'start-with-one-workflow', 'what-ships-and-what-is-planned',
]) agentBookmarks[id] = concepts + '#' + id;
for (const id of ['1-create-a-billing-agent', '2-check-the-balance', '3-test-the-permission-rule', 'put-the-agent-to-work']) {
	agentBookmarks[id] = tutorial + '#' + id;
}
