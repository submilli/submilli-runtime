// Harness tutorials name their integration in the invitation's headline and
// analytics, showing which integrations readers build with. Keys are page slugs.
const INTEGRATIONS = new Map([
	['tutorials/connect-deepagents', { id: 'deep_agents', name: 'Deep Agents' }],
	['tutorials/connect-mastra', { id: 'mastra', name: 'Mastra' }],
	['tutorials/connect-openai-agents', { id: 'openai_agents', name: 'OpenAI Agents' }],
	['tutorials/connect-claude-agent-sdk', { id: 'claude_agent_sdk', name: 'the Claude Agent SDK' }],
	['tutorials/connect-vercel-ai-sdk', { id: 'vercel_ai_sdk', name: 'the Vercel AI SDK' }],
]);

export function invitationFor(slug: string) {
	const integration = INTEGRATIONS.get(slug);
	return integration
		? { integration: integration.id, headline: `Building with ${integration.name}?` }
		: { integration: 'none', headline: 'Building with Submilli?' };
}
