import type { VersionRelease } from '../types/versions';

/**
 * The install list and the "new version" indicator, projected from the
 * backend's listing. The backend decides which releases are offered
 * (`VersionRelease.offer`) and which is the latest stable release
 * (`VersionRelease.latestStable`); this module adds what the user has:
 *
 * - An installed version is always listed, even when the backend does not
 *   offer it or the listing no longer carries it.
 * - Pre-releases are listed when the user asks for them.
 * - The new-version indicator follows a version installed since the listing.
 */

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

/** The newest stable release that installs here, as the backend marks it. */
export function latestStableRelease(availableVersions: VersionRelease[]): VersionRelease | null {
  return availableVersions.find((release) => release.latestStable === true) ?? null;
}

/**
 * Whether the latest stable release is newer than every installed version, as
 * the backend compared them when it listed the releases. A version installed
 * since counts at once when it is that release.
 */
export function hasNewerStableRelease(availableVersions: VersionRelease[], installedVersions: string[]): boolean {
  const latest = latestStableRelease(availableVersions);
  return latest?.newerThanInstalled === true && !installedVersions.includes(latest.tagName);
}
