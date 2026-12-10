import type { VersionRelease } from '../types/versions';

/**
 * Which upstream releases the version manager offers, shared by the install
 * list and the "new version" indicator.
 *
 * - An installed version is always listed, even when newer releases or a
 *   pre-release flag would otherwise hide it.
 * - Pre-releases are not offered. The backend marks a release as a
 *   pre-release when its publisher does or when its tag carries a semantic
 *   version pre-release part (`v0.21.3-rc0`).
 * - For semantic version tags, only the newest patch of each major.minor is
 *   offered (`v1.1.3` hides `v1.1.2`; `v1.2.0` is still offered), separately
 *   for each build a `+…` part names (`v1.1.1+cuda-12`, `v1.1.1+cpu`): the
 *   build part never orders versions. Tags that are not semantic versions are
 *   offered as published.
 * - A release the backend reports cannot install here is still listed, with
 *   its reason, but never hides an older one that can, and is never the
 *   "new version".
 */

interface ParsedVersion {
  major: number;
  minor: number;
  patch: number;
  /** The `+…` build part, or empty. */
  build: string;
}

// A pre-release part is excluded here: such tags are never stable releases.
function parseStableVersion(tag: string): ParsedVersion | null {
  const match = tag.trim().match(/^v?(\d+)\.(\d+)\.(\d+)(\+[0-9A-Za-z.-]+)?$/);
  if (!match) return null;
  return { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]), build: match[4] ?? '' };
}

function installsHere(release: VersionRelease): boolean {
  return release.installAvailability !== 'unavailable';
}

function compareVersions(a: ParsedVersion, b: ParsedVersion): number {
  return a.major - b.major || a.minor - b.minor || a.patch - b.patch;
}

function newestPatchPerMinor(stable: VersionRelease[]): Set<string> {
  type Newest = Map<string, { release: VersionRelease; version: ParsedVersion }>;
  // The newest release of each line and build, and the newest that installs.
  const newest: Newest = new Map();
  const newestInstallable: Newest = new Map();
  const offered = new Set<string>();
  const keep = (map: Newest, line: string, release: VersionRelease, version: ParsedVersion) => {
    const current = map.get(line);
    if (!current || compareVersions(version, current.version) > 0) {
      map.set(line, { release, version });
    }
  };
  for (const release of stable) {
    const version = parseStableVersion(release.tagName);
    if (!version) {
      offered.add(release.tagName);
      continue;
    }
    const line = `${version.major}.${version.minor}${version.build}`;
    keep(newest, line, release, version);
    if (installsHere(release)) keep(newestInstallable, line, release, version);
  }
  for (const { release } of newest.values()) offered.add(release.tagName);
  for (const { release } of newestInstallable.values()) offered.add(release.tagName);
  return offered;
}

/** Releases to list for installation, in upstream order, with installed versions kept. */
export function installableReleaseListing(
  availableVersions: VersionRelease[],
  installedVersions: string[],
): VersionRelease[] {
  const installed = new Set(installedVersions);
  const offered = newestPatchPerMinor(availableVersions.filter((release) => !release.prerelease));
  const rows = availableVersions.filter(
    (release) => installed.has(release.tagName) || offered.has(release.tagName),
  );
  const listed = new Set(rows.map((release) => release.tagName));
  for (const tag of installedVersions) {
    if (!listed.has(tag)) {
      // Installed metadata stays authoritative even if its release was
      // removed upstream or discovery is temporarily unavailable.
      rows.push({ tagName: tag, name: tag, publishedAt: '', prerelease: false });
      listed.add(tag);
    }
  }
  return rows;
}

/**
 * The newest stable release that installs here: the highest semantic version
 * when tags are semantic versions, otherwise the first such release upstream
 * lists.
 */
export function latestStableRelease(availableVersions: VersionRelease[]): VersionRelease | null {
  const stable = availableVersions.filter((release) => !release.prerelease && installsHere(release));
  let latest: { release: VersionRelease; version: ParsedVersion } | null = null;
  for (const release of stable) {
    const version = parseStableVersion(release.tagName);
    if (version && (!latest || compareVersions(version, latest.version) > 0)) {
      latest = { release, version };
    }
  }
  return latest?.release ?? stable[0] ?? null;
}

/**
 * Whether the latest stable release is newer than every installed version.
 * Versions compare without their build part, so `v1.1.1+cpu` installed means
 * `v1.1.1+cuda-12` is not a new version.
 */
export function hasNewerStableRelease(availableVersions: VersionRelease[], installedVersions: string[]): boolean {
  const latest = latestStableRelease(availableVersions);
  if (!latest) return false;
  if (installedVersions.includes(latest.tagName)) return false;
  const latestVersion = parseStableVersion(latest.tagName);
  if (!latestVersion) return true;
  return !installedVersions.some((tag) => {
    const version = parseStableVersion(tag);
    return version !== null && compareVersions(version, latestVersion) >= 0;
  });
}
