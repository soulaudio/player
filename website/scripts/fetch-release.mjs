// Resolve the latest release at BUILD time and write it to src/data/release.json.
//
// Doing this at build time rather than in the browser means no GitHub API call
// per visitor (and no rate limit), and the page ships as static HTML with real
// URLs in it. The cost is that the site must be redeployed when a release
// publishes, which release.yml triggers.
//
// Asset filenames carry the version, so they are matched by shape, not spelled
// out. If the release pipeline renames an asset, the matching `download` entry
// goes missing and the build fails loudly rather than shipping a dead button.

import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const OUT = resolve(HERE, '../src/data/release.json');
const REPO = process.env.SOUL_AUDIO_PLAYER_REPO ?? 'soulaudio/player';

/** Each download the page offers, and how to recognise its asset. */
const WANTED = [
  { id: 'windows-x86_64', os: 'Windows', label: '.exe installer', arch: 'x86_64', match: (n) => n.endsWith('-setup.exe') },
  { id: 'macos-universal', os: 'macOS', label: '.dmg (universal)', arch: 'Apple silicon + Intel', match: (n) => n.endsWith('_universal.dmg') },
  { id: 'linux-deb-x86_64', os: 'Linux', label: '.deb', arch: 'x86_64', match: (n) => n.endsWith('_amd64.deb') },
  { id: 'linux-deb-aarch64', os: 'Linux', label: '.deb', arch: 'aarch64', match: (n) => n.endsWith('_arm64.deb') },
  { id: 'linux-rpm-x86_64', os: 'Linux', label: '.rpm', arch: 'x86_64', match: (n) => n.endsWith('.x86_64.rpm') },
  { id: 'linux-rpm-aarch64', os: 'Linux', label: '.rpm', arch: 'aarch64', match: (n) => n.endsWith('.aarch64.rpm') },
  { id: 'linux-appimage-x86_64', os: 'Linux', label: '.AppImage', arch: 'x86_64', match: (n) => n.endsWith('_x86_64.AppImage') },
  { id: 'linux-appimage-aarch64', os: 'Linux', label: '.AppImage', arch: 'aarch64', match: (n) => n.endsWith('_aarch64.AppImage') },
  { id: 'linux-flatpak-x86_64', os: 'Linux', label: 'Flatpak bundle', arch: 'x86_64', match: (n) => n.endsWith('_x86_64.flatpak') },
  { id: 'linux-flatpak-aarch64', os: 'Linux', label: 'Flatpak bundle', arch: 'aarch64', match: (n) => n.endsWith('_aarch64.flatpak') },
];

const headers = { Accept: 'application/vnd.github+json', 'User-Agent': 'soul-audio-player-website' };
if (process.env.GITHUB_TOKEN) headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;

const res = await fetch(`https://api.github.com/repos/${REPO}/releases/latest`, { headers });

// A repo with no "latest" release yet makes /releases/latest return 404: either
// it is brand new, or its only releases are drafts/prereleases (the server's tag
// is published `--latest=false`, so it never becomes "latest"). That is NOT a
// build failure. The site should ship a plainer page with no download buttons
// until the first desktop release publishes, at which point release.yml
// redeploys it. The download template already drops any platform whose asset is
// absent, so an empty download set renders cleanly. Any OTHER non-OK status
// (rate limit, 5xx, ...) is a real error and still fails the build loudly.
let release = null;
if (res.status === 404) {
  console.warn(`no published "latest" release for ${REPO} yet; building the site with no downloads`);
} else if (!res.ok) {
  throw new Error(`GitHub returned ${res.status} ${res.statusText} for the latest release of ${REPO}`);
} else {
  release = await res.json();
}

const downloads = [];
if (release) {
  const missing = [];
  for (const want of WANTED) {
    const asset = release.assets.find((a) => want.match(a.name));
    if (!asset) {
      missing.push(want.id);
      continue;
    }
    downloads.push({
      id: want.id,
      os: want.os,
      label: want.label,
      arch: want.arch,
      name: asset.name,
      url: asset.browser_download_url,
      size: asset.size,
    });
  }

  // A release that exists but is missing an expected asset is still a hard error:
  // it means the pipeline renamed something or published incompletely, and a dead
  // download button must never ship. (This only applies once there IS a release.)
  if (missing.length) {
    throw new Error(
      `release ${release.tag_name} has no asset matching: ${missing.join(', ')}. ` +
        `Either the pipeline renamed something, or the release is incomplete.`,
    );
  }
}

const data = release
  ? {
      version: release.tag_name.replace(/^v/, ''),
      tag: release.tag_name,
      published: release.published_at,
      releaseUrl: release.html_url,
      checksums: release.assets.find((a) => a.name === 'SHA256SUMS')?.browser_download_url ?? null,
      downloads,
    }
  : {
      version: null,
      tag: null,
      published: null,
      releaseUrl: `https://github.com/${REPO}/releases`,
      checksums: null,
      downloads,
    };

await mkdir(dirname(OUT), { recursive: true });
await writeFile(OUT, `${JSON.stringify(data, null, 2)}\n`);

// Served at /version.json: what the live site is currently advertising. The
// scheduled job compares it against the latest release to decide whether the
// page has fallen behind, and the deploy checks it afterwards to confirm the
// new build is really the one being served.
const MARKER = resolve(HERE, '../public/version.json');
await mkdir(dirname(MARKER), { recursive: true });
await writeFile(MARKER, `${JSON.stringify({ version: data.version, tag: data.tag }, null, 2)}\n`);

console.log(
  release
    ? `release ${data.tag}: ${downloads.length} downloads -> src/data/release.json`
    : `no release yet: 0 downloads -> src/data/release.json`,
);
