import { productForPathname, type DocsProduct } from './product-routing.ts';

// Shortcuts complement full-text search. Include the exact Console labels and
// command errors so readers can paste what they see, even outside the right book.
interface Guide {
	path: string;
	title: string;
	terms: string;
	starter?: boolean;
}

const setup = 'agents/quickstart/';
const channels = 'agents/channels-and-triggers/';
export const guides: Guide[] = [
	{ path: 'agents/first-agent/', title: 'Create your first agent', terms: 'quickstart quick start run create build agent getting started billing helper', starter: true },
	{ path: '', title: 'What is Submilli Agents?', terms: 'submilli overview what are does do work use cases platform' },
	{ path: setup, title: 'Agent setup and troubleshooting', terms: 'workspace sign in invitation access model' },
	{ path: 'runtime/quickstart/', title: 'Run a local program', terms: 'quickstart quick start first runtime example getting started local no model key', starter: true },
	{ path: 'agents/permissions-and-approvals/', title: 'Set permissions and approvals', terms: 'access rules ask human ask admin', starter: true },
	{ path: 'runtime/install/', title: 'Install the CLI and server', terms: 'installation download submilli windows mac linux macos wsl', starter: true },
	{ path: 'agents/reference/concepts/#spaces-and-declarative-yaml', title: 'How Spaces work', terms: 'space workspace workspaces grants roles access permissions role grant what does' },
	{ path: 'agents/reference/concepts/#skills-and-reusable-code', title: 'Skills and reusable code', terms: 'skill function functions learner what does' },
	{ path: setup + '#sign-in-to-your-workspace', title: 'Sign in to your workspace', terms: 'invited email address Google Microsoft login invitation link account' },
	{ path: setup + '#you-can-sign-in-but-cant-create-an-agent', title: 'Signed in but can’t create an agent', terms: 'cannot cant default space user admin access missing role' },
	{ path: setup + '#sign-in-returns-not_a_user', title: 'Fix a sign-in error (not_a_user)', terms: 'http 403 forbidden login workspace' },
	{ path: setup + '#set-up-your-assistant', title: 'Set up your assistant', terms: 'connect model provider' },
	{ path: setup + '#restore-your-assistant', title: 'Restore your assistant', terms: 'repair model configuration' },
	{ path: setup + '#get-access-to-your-assistant', title: 'Get access to your assistant', terms: 'missing chat permission' },
	{ path: setup + '#find-the-program-results', title: 'Inspect a session and verify the results', terms: 'what happened steps program activity no sessions newest blocked request permissiondeniederror' },
	{ path: channels + '#call-an-agent-from-your-backend-with-an-api-trigger', title: 'Call an agent with an API trigger', terms: 'backend request connect' },
	{ path: channels + '#slack-socket-mode-channel', title: 'Connect Slack', terms: 'set up socket mode channel bot' },
	{ path: channels + '#cron-schedule-trigger', title: 'Schedule an agent', terms: 'cron trigger' },
	{ path: 'agents/security/', title: 'Review the security architecture', terms: 'vault secrets credentials isolation' },
	{ path: 'agents/workspace-mcp/', title: 'Connect a coding agent with Workspace MCP', terms: 'codex cursor claude code' },
	{ path: 'runtime/blueprints/start-a-blueprint/', title: 'Create a Blueprint', terms: 'blueprints policies start' },
	{ path: 'runtime/reference/permissions/', title: 'Look up permission rules', terms: 'permissions reference' },
	{ path: 'runtime/server/connect-the-cli/#give-it-the-token', title: 'Set the server token', terms: 'submilli_server_token is not set authentication' },
	{ path: 'runtime/quickstart/#the-job-someone-else-asked-it-to-do', title: 'Check the expected permission denial', terms: 'permissiondeniederror denied permission' },
];

function words(value: string) {
	return value.toLowerCase().match(/[a-z0-9]+/g) ?? [];
}

const filler = new Set('a an the i do my how to with for your in and is can'.split(' '));
export function findGuides(query: string, current: DocsProduct, scope?: DocsProduct) {
	const terms = words(query).filter(word => !filler.has(word));
	if (query.trim() && (!terms.length || terms.join('').length < 3)) return [];
	return guides.filter(guide => {
		const product = productForPathname('/docs/' + guide.path);
		if (scope && scope !== product) return false;
		if (!terms.length) return guide.starter;
		const labels = new Set(words([product, guide.title, guide.terms].join(' ')));
		return terms.every(term => labels.has(term));
	}).sort((a, b) => Number(productForPathname('/docs/' + b.path) === current) - Number(productForPathname('/docs/' + a.path) === current)).slice(0, 4);
}
