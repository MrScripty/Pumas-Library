import { describe, expect, it } from 'vitest';
import type { VersionRelease } from '../types/versions';
import {
  hasNewerStableRelease,
  hasPrereleaseOffers,
  installableReleaseListing,
  latestStableRelease,
} from './releaseListing';

function release(tagName: string, prerelease = false): VersionRelease {
  return { tagName, name: tagName, publishedAt: '', prerelease, offer: prerelease ? 'prerelease' : 'offered' };
}

function superseded(tagName: string): VersionRelease {
  return { ...release(tagName), offer: 'superseded' };
}

function unavailable(tagName: string): VersionRelease {
  return { ...release(tagName), installAvailability: 'unavailable', unavailableReason: 'no build for this platform' };
}

const tags = (releases: VersionRelease[]) => releases.map((item) => item.tagName);

describe('installable release listing', () => {
  // The backend decides what is offered; see `version_release_listing` in
  // pumas-core for the rules.
  it('lists the releases the backend offers, in upstream order', () => {
    const available = [release('v3.0.0'), release('v2.0.1'), superseded('v2.0.0'), release('b12129', true), unavailable('v1.2.1')];
    expect(tags(installableReleaseListing(available, []))).toEqual(['v3.0.0', 'v2.0.1', 'v1.2.1']);
  });

  it('lists pre-releases when asked for, in upstream order', () => {
    const available = [release('b12130', true), release('v1.1.1+cpu'), release('b12129', true), superseded('v1.1.0+cpu')];
    expect(tags(installableReleaseListing(available, [], true))).toEqual(['b12130', 'v1.1.1+cpu', 'b12129']);
    expect(hasPrereleaseOffers(available)).toBe(true);
    expect(hasPrereleaseOffers([release('v1.1.1+cpu')])).toBe(false);
  });

  it('keeps installed versions that are superseded or pre-releases', () => {
    const available = [release('v0.22.0'), release('v0.21.3-rc0', true), release('v0.21.2'), superseded('v0.21.1')];
    expect(tags(installableReleaseListing(available, ['v0.21.1', 'v0.21.3-rc0']))).toEqual(['v0.22.0', 'v0.21.3-rc0', 'v0.21.2', 'v0.21.1']);
  });

  it('keeps installed versions upstream no longer lists, after the listed releases', () => {
    expect(tags(installableReleaseListing([release('v2.10.0')], ['v2.8.0']))).toEqual(['v2.10.0', 'v2.8.0']);
    expect(tags(installableReleaseListing([], ['v2.8.0']))).toEqual(['v2.8.0']);
  });
});

function latest(tagName: string, newerThanInstalled = false): VersionRelease {
  return { ...release(tagName), latestStable: true, newerThanInstalled };
}

describe('latest stable release', () => {
  // The backend marks it; see `version_release_listing` in pumas-core.
  it('is the release the backend marks', () => {
    expect(latestStableRelease([release('b12129', true), release('v0.20.8'), latest('v0.22.0')])?.tagName).toBe('v0.22.0');
    expect(latestStableRelease([release('b2', true), release('b1')])).toBeNull();
  });
});

describe('newer stable release', () => {
  // The backend compares the installed versions; see `version_release_listing`.
  it('is the backend comparison of the latest stable release', () => {
    expect(hasNewerStableRelease([latest('v1.1.1', true), release('v1.1.0')], ['v1.1.0'])).toBe(true);
    expect(hasNewerStableRelease([latest('v1.1.1', false), release('v1.1.0')], ['v1.1.1'])).toBe(false);
    expect(hasNewerStableRelease([release('b2', true)], [])).toBe(false);
  });

  it('is not new once that release is installed', () => {
    expect(hasNewerStableRelease([latest('v1.1.1', true)], ['v1.1.0', 'v1.1.1'])).toBe(false);
  });
});
