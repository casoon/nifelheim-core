import { readFile } from 'node:fs/promises';
import { docsSchema } from '@casoon/pages-theme/content';
import { defineCollection } from 'astro:content';
import type { Loader } from 'astro/loaders';

// The pages in docs/ are plain GitHub Markdown (a `# Title` line, links to `other.md`), so
// they read the same on GitHub and need no frontmatter. This loader gives each page its place
// in the sidebar, takes the title from the first heading and rewrites the links: to another
// docs page → its page on this site; to anything else in the repository (source,
// NOTICE) → GitHub. The terms of use stay on GitHub.

const REPO = 'https://github.com/casoon/nifelheim-core/blob/main/';

/** docs file → id on the site (`group/page`) with sidebar order and lead. */
const pages: Record<string, { id: string; order: number; description: string }> = {
  'README.md': { id: 'index', order: 0, description: 'What the documentation covers and where to start.' },
  'installation.md': { id: 'start/installation', order: 1, description: 'Requirements, building from source, the model worker and the data directory.' },
  'offline-operation.md': { id: 'start/offline-operation', order: 2, description: 'What runs without a network, what needs one, and how to check.' },
  'operating-modes.md': { id: 'start/operating-modes', order: 3, description: 'The two working modes Automatik and Bearbeiten and how they share one project.' },
  'model-management.md': { id: 'start/model-management', order: 4, description: 'Model catalogue, installation, checksums and licence status.' },
  'typst-import.md': { id: 'start/typst-import', order: 5, description: 'Reading Typst manuscripts and the nifelheim function set for directions.' },
  'cli-reference.md': { id: 'reference/cli', order: 1, description: 'All nifelheim commands, generated from the help of the built CLI.' },
  'onml-reference.md': { id: 'reference/onml', order: 2, description: 'ONML 1.0, the directing format, generated from the machine-readable schema.' },
  'rest-reference.md': { id: 'reference/rest', order: 3, description: 'The local REST gateway: endpoints, errors and limits.' },
  'mcp-reference.md': { id: 'reference/mcp', order: 4, description: 'The local MCP server and its sixteen tools.' },
  'worker-protocol.md': { id: 'reference/worker-protocol', order: 5, description: 'The line-delimited JSON protocol between engine and model worker.' },
  'privacy-and-rights.md': { id: 'project/privacy-and-rights', order: 1, description: 'Privacy, voice rights and licence notes. Not legal advice.' },
  'supply-chain.md': { id: 'project/supply-chain', order: 2, description: 'Advisory checks, SBOM, leak check and reproducible builds.' },
};

function hrefFor(fromId: string, target: string): string {
  const [path, hash = ''] = target.split('#');
  const anchor = hash ? `#${hash}` : '';
  const page = pages[path];
  if (page) {
    const up = fromId === 'index' ? '' : '../'.repeat(fromId.split('/').length);
    return `${up}${page.id === 'index' ? '' : `${page.id}/`}${anchor}`;
  }
  // Everything else lives in the repository; paths are relative to docs/.
  const repoPath = new URL(path, 'file:///docs/').pathname.slice(1);
  return `${REPO}${repoPath}${anchor}`;
}

function docsLoader(): Loader {
  return {
    name: 'nifelheim-docs',
    async load({ store, parseData, renderMarkdown, generateDigest }) {
      store.clear();
      for (const [file, meta] of Object.entries(pages)) {
        const filePath = `../docs/${file}`;
        const source = await readFile(filePath, 'utf8');
        const title = /^# (.+)$/m.exec(source)?.[1].replace(/`/g, '') ?? meta.id;
        const body = source
          .replace(/^# .+\n+/m, '')
          .replace(/\]\((?!https?:|mailto:|#)([^)\s]+)\)/g, (_, target) => `](${hrefFor(meta.id, target)})`);
        const data = await parseData({
          id: meta.id,
          data: { title, description: meta.description, order: meta.order },
          filePath,
        });
        store.set({
          id: meta.id,
          data,
          body,
          filePath,
          digest: generateDigest(body),
          rendered: await renderMarkdown(body),
        });
      }
    },
  };
}

export const collections = { docs: defineCollection({ loader: docsLoader(), schema: docsSchema }) };
