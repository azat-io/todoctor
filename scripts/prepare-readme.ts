import { writeFile, readFile } from 'node:fs/promises'

/**
 * Prepare the release checkout's README for npm's light background.
 */
let readmePath = new URL('../readme.md', import.meta.url)
let readme = await readFile(readmePath, 'utf8')
let npmReadme = readme
  .replaceAll(
    /<!-- npm:exclude:start -->.*?<!-- npm:exclude:end -->\n\n?/gsu,
    block => (block.includes('<!-- npm:exclude:start -->', 1) ? block : ''),
  )
  .replaceAll('#gh-light-mode-only', '')

if (
  npmReadme.includes('<!-- npm:exclude:') ||
  npmReadme.includes('#gh-dark-mode-only')
) {
  throw new Error('README contains unprocessed npm exclusions or dark images')
}

await writeFile(readmePath, npmReadme)
