import type { VersionRelease } from '../types/versions';

/**
 * The install list and the "new version" indicator, projected from the
 * backend's listing. The backend decides which releases are offered
 * (`VersionRelease.offer`); this module adds the user's choices:
 *
 * - An installed version is always listed, even when the backend does not
 *   offer it or the listing no longer carries it.
 * - Pre-releases are listed when the user asks for them.
 */

interface ParsedVersion {
  major: number;
  minor: number;
  patch: number;
}

// A pre-release part is excluded here: such tags are never stable releases.
function parseStableVersion(tag: string): ParsedVersion | null {
  const match = tag.trim().match(/^v?(\d+)\.(\d+)\.(\d+)(\+[0-9A-Za-z.-]+)?$/);
  if (!match) return null;
  return { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]) };
}

function installsHere(release: VersionRelease): boolean {
  return release.installAvailability !== 'unavailable';
}

function compareVersions(a: ParsedVersion, b: ParsedVersion): number {
  return a.major - b.major || a.minor - b.minor || a.patch - b.patch;
}

/** Whether the listing has pre-releases a user can ask to see. */
export function hasPrereleaseOffers(availableVersions: VersionRelease[]): boolean {
  return availableVersions.some((release) => release.offer === 'prerelease');
}

/**
 * Releases to list for installation, in upstream order: the ones the backend
 * offers, its pre-releases when `showPrereleases`, and every installed
 * version.
 */
export function installableReleaseListing(
  availableVersions: VersionRelease[],
  installedVersions: string[],
  showPrereleases = false,
): VersionRelease[] {
  const installed = new Set(installedVersions);
  const rows = availableVersions.filter(
    (release) =>
      installed.has(release.tagName) ||
      release.offer === 'offered' ||
      (showPrereleases && release.offer === 'prerelease'),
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
