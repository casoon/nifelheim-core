// @ts-check
import casoonPages from '@casoon/pages-theme';
import { defineConfig } from 'astro/config';

// Project page: https://casoon.github.io/nifelheim-core/ — `base` is the GitHub Pages path.
export default defineConfig({
  site: 'https://casoon.github.io/nifelheim-core',
  base: '/nifelheim-core/',
  integrations: [
    casoonPages({
      name: 'nifelheim-core',
      description:
        'Local production engine for speech, audiobooks, audio drama and video dubbing: CLI, REST and MCP over one core, ONML as the directing format. macOS on Apple Silicon.',
      tagline: 'Local engine for audiobooks and voice',
      website: 'https://www.nifelheim.de',
      repo: 'casoon/nifelheim-core',
      // No release yet; set the version with the first tag.
      version: false,
      license: 'Apache-2.0',
      // Only [Unreleased] so far, and its links are relative to the repository; turn the
      // changelog page on with the first release.
      changelog: false,
      catalog: false,
      showcase: false,
      useCases: false,
      docsGroups: {
        start: 'Getting started',
        reference: 'Reference',
        project: 'Project',
      },
    }),
  ],
});
