// @ts-check
import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";
import sitemap from "@astrojs/sitemap";
import { satteri } from "@astrojs/markdown-satteri";
import { submilliDark, submilliLight } from "./src/code-themes.mjs";
import { securityAside } from "./src/plugins/satteri-security-aside.mjs";
import { runtimeLinks } from "./src/plugins/satteri-runtime-links.mjs";
import { agentDocs } from "./src/plugins/agent-docs.ts";
import { codeBlocks } from "./src/plugins/code-blocks.mjs";

import { legacyDocsRoutes, legacyRedirectRoutes } from "./src/lib/legacy-docs.ts";

export default defineConfig({
  site: "https://submilli.ai",
  base: "/docs",
  // A hover fetch races the navigation in WebKit and cannot be reused on
  // password-protected hosts. Fetch each chapter once when it opens.
  prefetch: false,
  redirects: { ...legacyDocsRoutes, ...legacyRedirectRoutes },
  // Match the URL prefix on static hosts that publish dist/ at the domain root.
  outDir: "./dist/docs",
  markdown: {
    // Starlight adds its own aside plugin after ours; `:::security` is the
    // fifth callout the design specifies for runtime-enforcement facts, and
    // `runtimeLinks` keeps links inside `docs/` pointing at `/docs/runtime/*`.
    processor: satteri({ mdastPlugins: [securityAside(), runtimeLinks()] }),
  },
  integrations: [
    agentDocs(),
    // Standalone embeds are noindex duplicates of the canonical video pages.
    sitemap({ filter: (page) => !new URL(page).pathname.startsWith("/docs/videos/embed/") }),
    starlight({
      routeMiddleware: "./src/video-route-data.ts",
      title: "Submilli Docs",
      description:
        "Documentation for Submilli Agents and the open-source Submilli Runtime.",
      customCss: [
        "@fontsource/ibm-plex-mono/400.css",
        "@fontsource/ibm-plex-mono/500.css",
        "@fontsource/ibm-plex-mono/600.css",
        "./src/styles/theme.css",
      ],
      lastUpdated: true,
      // Both documentation folders live outside the default docs collection
      // directory, so Starlight must run its Markdown transforms on both.
      markdown: { processedDirs: ["../docs", "../docs-agents"] },
      components: {
        ThemeProvider: "./src/components/ThemeProvider.astro",
        Head: "./src/components/Head.astro",
        Header: "./src/components/Header.astro",
        Search: "./src/components/Search.astro",
        SiteTitle: "./src/components/SiteTitle.astro",
        SocialIcons: "./src/components/GitHubLink.astro",
        ThemeSelect: "./src/components/ThemeSelect.astro",
        MobileMenuFooter: "./src/components/MobileMenuFooter.astro",
        PageTitle: "./src/components/PageTitle.astro",
        MarkdownContent: "./src/components/VideoContent.astro",
        Hero: "./src/components/Hero.astro",
        Footer: "./src/components/Footer.astro",
        Pagination: "./src/components/Pagination.astro",
        EditLink: "./src/components/EditLink.astro",
        LastUpdated: "./src/components/LastUpdated.astro",
      },
      expressiveCode: {
        plugins: [codeBlocks()],
        themes: [submilliDark, submilliLight],
        useStarlightDarkModeSwitch: true,
        useStarlightUiThemeColors: false,
        styleOverrides: {
          borderRadius: "8px",
          borderWidth: "1px",
          borderColor: "var(--sl-color-hairline)",
          codeFontFamily: "var(--sl-font-mono)",
          codeFontSize: "0.875rem",
          codeLineHeight: "1.75",
          codePaddingBlock: "0.875rem",
          codePaddingInline: "1.125rem",
          uiFontFamily: "var(--sl-font-mono)",
          uiFontSize: "0.78125rem",
          focusBorder: "var(--sl-color-accent)",
          frames: {
            editorBackground: "var(--sub-code-bg)",
            terminalBackground: "var(--sub-code-bg)",
            editorTabBarBackground: "transparent",
            editorActiveTabBackground: "transparent",
            editorActiveTabForeground: "var(--sl-color-gray-2)",
            editorActiveTabIndicatorTopColor: "transparent",
            editorActiveTabIndicatorBottomColor: "transparent",
            editorActiveTabIndicatorHeight: "0",
            editorTabBarBorderBottomColor: "var(--sl-color-hairline)",
            editorTabBorderRadius: "0",
            editorTabsMarginInlineStart: "0.5rem",
            terminalTitlebarBackground: "transparent",
            terminalTitlebarForeground: "var(--sl-color-gray-2)",
            terminalTitlebarBorderBottomColor: "var(--sl-color-hairline)",
            terminalTitlebarDotsOpacity: "0",
            frameBoxShadowCssValue: "none",
            inlineButtonBackground: "transparent",
            inlineButtonBackgroundIdleOpacity: "0",
            inlineButtonBackgroundHoverOrFocusOpacity: "0",
            inlineButtonBorder: "var(--sl-color-hairline)",
            inlineButtonBorderOpacity: "0",
            inlineButtonForeground: "var(--sl-color-gray-2)",
            // Neutral feedback keeps a successful copy action quiet in both themes.
            tooltipSuccessBackground: "var(--sl-color-gray-6)",
            tooltipSuccessForeground: "var(--sl-color-gray-1)",
          },
          textMarkers: {
            markBackground: "var(--sub-code-hl)",
            markBorderColor: "var(--sl-color-text-accent)",
            lineMarkerAccentWidth: "2px",
          },
        },
      },
      social: [
        {
          icon: "github",
          label: "GitHub",
          href: "https://github.com/submilli/submilli-runtime",
        },
      ],
      editLink: {
        baseUrl: "https://github.com/submilli/submilli-runtime/edit/main/docs-site/",
      },
      sidebar: [
        {
          label: "Submilli Agents",
          items: [
            {
              label: "Start here",
              items: [
                { label: "What is Submilli Agents?", slug: "index" },
                { label: "Create your first agent", slug: "agents/first-agent" },
                { label: "Setup and troubleshooting", slug: "agents/quickstart" },
              ],
            },
            {
              label: "Concepts",
              items: [
                { label: "How agents learn", slug: "agents/learning" },
                { label: "Security architecture", slug: "agents/security" },
              ],
            },
            {
              label: "Guides",
              items: [
                { label: "Workspace MCP", slug: "agents/workspace-mcp" },
                { label: "Channels and triggers", slug: "agents/channels-and-triggers" },
                { label: "Embed Pi with External Channels", slug: "agents/embedded-pi" },
                { label: "Packages, outbound MCP, and secrets", slug: "agents/tools-and-mcp" },
                { label: "Permissions and approvals", slug: "agents/permissions-and-approvals" },
                { label: "Review learned Functions", slug: "agents/review-learned-functions" },
                { label: "Deploy in your cloud", slug: "agents/deploy-byoc" },
              ],
            },
            {
              label: "Reference",
              collapsed: true,
              items: [
                { label: "Concepts and architecture", slug: "agents/reference/concepts" },
                { label: "Resources", slug: "agents/reference/resources" },
                { label: "Workspace MCP tools", slug: "agents/reference/workspace-mcp" },
                { label: "HTTP API", slug: "agents/reference/api" },
              ],
            },
          ],
        },
        {
          label: "Submilli Runtime",
          items: [
            {
              label: "Start here",
              items: [
                { label: "Overview", slug: "runtime" },
                { autogenerate: { directory: "../docs/part-1-start-here" } },
              ],
            },
            { label: "Blueprints", collapsed: true, items: [{ autogenerate: { directory: "../docs/part-2-blueprints" } }] },
            { label: "Packages", collapsed: true, items: [{ autogenerate: { directory: "../docs/part-3-packages" } }] },
            { label: "Server", collapsed: true, items: [{ autogenerate: { directory: "../docs/part-4-server" } }] },
            {
              label: "Tutorials",
              collapsed: true,
              // Starlight labels a nested autogenerated group with its directory
              // name, so the two folders are named here.
              items: [
                { label: "With your coding agent", collapsed: true, items: [{ autogenerate: { directory: "../docs/part-5-tutorials/with-your-coding-agent" } }] },
                "runtime/tutorials/diagnose-a-denial",
                "runtime/tutorials/verify-a-package-in-ci",
                "runtime/tutorials/manage-blueprints-in-git",
                "runtime/tutorials/add-the-github-mcp-server",
              ],
            },
            {
              label: "Harnesses",
              collapsed: true,
              items: [
                { label: "Harness integrations", slug: "runtime/tutorials/connect-a-harness" },
                {
                  label: "How-to",
                  collapsed: true,
                  items: [
                    { label: "Deep Agents", slug: "runtime/tutorials/connect-deepagents" },
                    { label: "Mastra", slug: "runtime/tutorials/connect-mastra" },
                    { label: "OpenAI Agents", slug: "runtime/tutorials/connect-openai-agents" },
                    { label: "Claude Agent SDK", slug: "runtime/tutorials/connect-claude-agent-sdk" },
                    { label: "Vercel AI SDK", slug: "runtime/tutorials/connect-vercel-ai-sdk" },
                  ],
                },
              ],
            },
            { label: "Reference", collapsed: true, items: [{ autogenerate: { directory: "../docs/part-6-reference" } }] },
            { label: "Video library", slug: "videos" },
          ],
        },
      ],
    }),
  ],
});
