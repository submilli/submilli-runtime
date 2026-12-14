import { defineCollection, z } from "astro:content";
import { glob } from "astro/loaders";
import { i18nLoader } from "@astrojs/starlight/loaders";
import { docsSchema, i18nSchema } from "@astrojs/starlight/schema";
import { runtimeSlugFromSource } from "./lib/product-routing.ts";

export const collections = {
  docs: defineCollection({
    loader: glob({
      pattern: ["docs-agents/**/*.md", "docs/**/*.md", "!docs/WRITING.md"],
      base: "..",
      generateId({ entry, data }) {
        const slug = typeof data.slug === "string" ? data.slug : "";
        if (entry.startsWith("docs-agents/")) {
          return slug === "" ? "index" : slug;
        }
        return runtimeSlugFromSource(slug);
      },
    }),
    schema: docsSchema({
      // The home page's "Next steps" cards, as slugs in the order shown.
      extend: z.object({
        nextSteps: z.array(z.string()).optional(),
        docType: z.enum(["tutorial", "how-to", "explanation", "reference"]).optional(),
        product: z.enum(["agents", "runtime"]).optional(),
      }),
    }),
  }),
  // UI strings the theme overrides (search placeholder, footer labels).
  i18n: defineCollection({ loader: i18nLoader(), schema: i18nSchema() }),
};
