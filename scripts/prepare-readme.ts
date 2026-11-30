import { writeFile, readFile } from 'node:fs/promises'

/**
 * Match each adjacent light/dark image pair in the GitHub README.
 */
const THEMED_IMAGES_PATTERN =
  /<a href="(?<lightHref>[^"]+)#gh-light-mode-only">\s*(?<lightImage><img\b[^>]*>)\s*<\/a>\s*<a href="(?<darkHref>[^"]+)#gh-dark-mode-only">\s*(?<darkImage><img\b[^>]*>)\s*<\/a>/gu

let readmePath = new URL('../readme.md', import.meta.url)
let readme = await readFile(readmePath, 'utf8')

/**
 * Preserve both themes in standard HTML for npm README renderers.
 */
let npmReadme = readme

for (let match of readme.matchAll(THEMED_IMAGES_PATTERN)) {
  let {
    lightImage = '',
    darkImage = '',
    lightHref = '',
    darkHref = '',
  } = match.groups ?? {}
  let lightSource = /\ssrc="(?<source>[^"]+)"/u.exec(lightImage)?.groups?.[
    'source'
  ]
  let darkSource = /\ssrc="(?<source>[^"]+)"/u.exec(darkImage)?.groups?.[
    'source'
  ]

  if (!lightSource || !darkSource || !lightHref || !darkHref) {
    throw new Error('README theme images must have sources and links')
  }

  let linksToImages = lightHref === lightSource && darkHref === darkSource

  if (!linksToImages && lightHref !== darkHref) {
    throw new Error('README theme images must link to the same destination')
  }

  let picture = [
    '<picture>',
    '  <source',
    `    srcset="${lightSource}"`,
    '    media="(prefers-color-scheme: light)"',
    '  />',
    '  <source',
    `    srcset="${darkSource}"`,
    '    media="(prefers-color-scheme: dark)"',
    '  />',
    `  ${lightImage}`,
    '</picture>',
  ].join('\n')

  if (!linksToImages) {
    picture = [
      `<a href="${lightHref}">`,
      picture.replaceAll(/^/gmu, '  '),
      '</a>',
    ].join('\n')
  }

  npmReadme = npmReadme.replace(match[0], () => picture)
}

if (
  npmReadme.includes('#gh-light-mode-only') ||
  npmReadme.includes('#gh-dark-mode-only')
) {
  throw new Error('README contains unconverted theme images')
}

await writeFile(readmePath, npmReadme)
