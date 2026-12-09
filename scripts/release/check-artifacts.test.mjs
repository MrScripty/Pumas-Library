import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { createHash } from 'node:crypto';
import { checkArtifacts, checkGitHubRelease, checkReleaseAssets, releaseAssetNames } from './check-artifacts.mjs';

const version = JSON.parse(fs.readFileSync(new URL('../../package.json', import.meta.url))).version;
const appImage = `PumasLibrary_${version}_Portable_Linux_x86_64.AppImage`;
const deb = `PumasLibrary_${version}_Setup_Linux_x86_64.deb`;
const fullNames = [
  `PumasLibrary_${version}_Portable_Linux_x86_64.AppImage`,
  `PumasLibrary_${version}_Setup_Linux_x86_64.deb`,
  `PumasLibrary_${version}_Setup_Windows_x86_64.exe`,
  `PumasLibrary_${version}_Portable_Windows_x86_64.exe`,
  `PumasLibrary_${version}_Setup_MacOS_arm64.dmg`,
];
const noInferenceNames = [
  `PumasLibrary_${version}_Portable_Linux_x86_64_NoInference.AppImage`,
  `PumasLibrary_${version}_Setup_Linux_x86_64_NoInference.deb`,
  `PumasLibrary_${version}_Setup_Windows_x86_64_NoInference.exe`,
  `PumasLibrary_${version}_Portable_Windows_x86_64_NoInference.exe`,
  `PumasLibrary_${version}_Setup_MacOS_arm64_NoInference.dmg`,
];
const headlessNames = [
  `PumasLibrary_${version}_Headless_Linux_x86_64_NoInference.tar.gz`,
  `PumasLibrary_${version}_Headless_MacOS_arm64_NoInference.tar.gz`,
  `PumasLibrary_${version}_Headless_Windows_x86_64_NoInference.zip`,
];
const inferenceNames = [
  `PumasLibrary_${version}_Headless_Linux_x86_64.tar.gz`,
  `PumasLibrary_${version}_Headless_MacOS_arm64.tar.gz`,
  `PumasLibrary_${version}_Headless_Windows_x86_64.zip`,
];
function fixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-artifacts-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  fs.writeFileSync(path.join(directory, appImage), 'appimage fixture');
  fs.writeFileSync(path.join(directory, deb), 'deb fixture');
  return directory;
}

test('installer inventory rejects missing, extra, empty and duplicate outputs', t => {
  const directory = fixture(t);
  assert.equal(checkArtifacts(directory, 'linux').length, 2);
  fs.unlinkSync(path.join(directory, deb));
  assert.throws(() => checkArtifacts(directory, 'linux'), /Invalid installer set/);
  fs.writeFileSync(path.join(directory, deb), '');
  assert.throws(() => checkArtifacts(directory, 'linux'), /Empty installer/);
  fs.writeFileSync(path.join(directory, deb), 'deb fixture');
  fs.writeFileSync(path.join(directory, 'stale.exe'), 'stale');
  assert.throws(() => checkArtifacts(directory, 'linux'), /Invalid installer set/);
  fs.unlinkSync(path.join(directory, 'stale.exe'));
  fs.mkdirSync(path.join(directory, 'linux-unpacked'));
  fs.writeFileSync(path.join(directory, 'linux-unpacked', 'internal.exe'), 'internal');
  assert.equal(checkArtifacts(directory, 'linux').length, 2);
  fs.rmSync(path.join(directory, 'linux-unpacked'), { recursive: true });
  for (const name of [`PumasLibrary_${version}_Setup_Windows_x86_64.exe`, `PumasLibrary_${version}_Portable_Windows_x86_64.exe`, `PumasLibrary_${version}_Setup_MacOS_arm64.dmg`]) {
    fs.writeFileSync(path.join(directory, name), 'installer fixture');
  }
  for (const name of [...noInferenceNames, ...headlessNames, ...inferenceNames]) {
    fs.writeFileSync(path.join(directory, name), 'variant fixture');
  }
  assert.equal(checkArtifacts(directory, 'all').length, 16);
  fs.mkdirSync(path.join(directory, 'duplicate'));
  fs.copyFileSync(path.join(directory, deb), path.join(directory, 'duplicate', deb));
  assert.throws(() => checkArtifacts(directory, 'all'), /Invalid installer set/);
});


test('required candidates include both Windows installers', t => {
  const directory = fixture(t);
  assert.throws(() => checkArtifacts(directory, 'required'), /Invalid installer set/);
  fs.writeFileSync(path.join(directory, `PumasLibrary_${version}_Setup_MacOS_arm64.dmg`), 'mac fixture');
  assert.throws(() => checkArtifacts(directory, 'required'), /Invalid installer set/);
  assert.throws(() => checkArtifacts(directory, 'all'), /Invalid installer set/);
  fs.writeFileSync(path.join(directory, `PumasLibrary_${version}_Setup_Windows_x86_64.exe`), 'partial Windows fixture');
  assert.throws(() => checkArtifacts(directory, 'required'), /Invalid installer set/);
  assert.throws(() => checkArtifacts(directory, 'all'), /Invalid installer set/);
  assert.throws(() => checkArtifacts(directory, 'win'), /Invalid installer set/);
  fs.writeFileSync(path.join(directory, `PumasLibrary_${version}_Portable_Windows_x86_64.exe`), 'portable fixture');
  for (const name of [...noInferenceNames, ...headlessNames, ...inferenceNames]) {
    fs.writeFileSync(path.join(directory, name), 'variant fixture');
  }
  assert.equal(checkArtifacts(directory, 'required').length, 16);
  assert.equal(checkArtifacts(directory, 'all').length, 16);
});

test('variant inventories isolate full, no-inference, and headless cohorts', t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-artifacts-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const cohort = (name, names) => {
    const dir = path.join(directory, name);
    fs.mkdirSync(dir);
    for (const file of names) fs.writeFileSync(path.join(dir, file), 'installer fixture');
    return dir;
  };
  const linuxFull = fullNames.slice(0, 2);
  const winFull = fullNames.slice(2, 4);
  const macFull = fullNames.slice(4, 5);
  assert.equal(checkArtifacts(cohort('linux', linuxFull), 'linux').length, 2);
  assert.equal(checkArtifacts(cohort('win', winFull), 'win').length, 2);
  assert.equal(checkArtifacts(cohort('mac', macFull), 'mac').length, 1);
  assert.equal(checkArtifacts(cohort('linux-no-inf', noInferenceNames.slice(0, 2)), 'linux-no-inference').length, 2);
  assert.equal(checkArtifacts(cohort('win-no-inf', noInferenceNames.slice(2, 4)), 'win-no-inference').length, 2);
  assert.equal(checkArtifacts(cohort('mac-no-inf', noInferenceNames.slice(4, 5)), 'mac-no-inference').length, 1);
  assert.equal(checkArtifacts(cohort('headless-linux', headlessNames.slice(0, 1)), 'headless-linux').length, 1);
  assert.equal(checkArtifacts(cohort('headless-macos', headlessNames.slice(1, 2)), 'headless-macos').length, 1);
  assert.equal(checkArtifacts(cohort('headless-windows', headlessNames.slice(2, 3)), 'headless-windows').length, 1);
  // Full cohorts reject no-inference lookalikes and vice versa.
  assert.throws(() => checkArtifacts(path.join(directory, 'linux'), 'linux-no-inference'), /Invalid installer set/);
  assert.throws(() => checkArtifacts(path.join(directory, 'linux'), 'bogus'), /Unknown platform/);
  // The assembled candidate still carries every cohort.
  for (const entry of fs.readdirSync(directory)) {
    fs.rmSync(path.join(directory, entry), { recursive: true });
  }
  for (const file of [...fullNames, ...noInferenceNames, ...headlessNames, ...inferenceNames]) {
    fs.writeFileSync(path.join(directory, file), 'installer fixture');
  }
  assert.equal(checkArtifacts(directory, 'all').length, 16);
  assert.equal(checkArtifacts(directory, 'required').length, 16);
});

test('inference inventory is mandatory and separately selectable', t => {
 const directory = fixture(t);
 fs.rmSync(path.join(directory, appImage)); fs.rmSync(path.join(directory, deb));
 assert.throws(() => checkArtifacts(directory, 'headless-inference-linux'));
 fs.writeFileSync(path.join(directory, inferenceNames[0]), 'archive fixture');
 assert.equal(checkArtifacts(directory, 'headless-inference-linux').length, 1);
});

const SOURCE = 'a'.repeat(40);
const sha = bytes => createHash('sha256').update(bytes).digest('hex');

/** A complete release as write-release-metadata.py lays it out. */
function releaseFixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-release-assets-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const { artifacts, metadata } = releaseAssetNames();
  const write = (name, bytes) => fs.writeFileSync(path.join(directory, name), bytes);
  for (const artifact of artifacts) {
    write(artifact, `${artifact} bytes`);
    write(`${artifact}.spdx.json`, JSON.stringify({
      spdxVersion: 'SPDX-2.3',
      SPDXID: 'SPDXRef-DOCUMENT',
      name: artifact,
      packages: [{ SPDXID: 'SPDXRef-Pumas', checksums: [{ algorithm: 'SHA256', checksumValue: sha(`${artifact} bytes`) }] }],
      relationships: [{ spdxElementId: 'SPDXRef-DOCUMENT', relationshipType: 'DESCRIBES', relatedSpdxElement: 'SPDXRef-Pumas' }],
    }));
  }
  const [checksums, notices, provenance, license] = metadata;
  write(notices, 'notices');
  write(license, 'license');
  write(provenance, `${JSON.stringify({
    _type: 'https://in-toto.io/Statement/v1',
    predicateType: 'https://slsa.dev/provenance/v1',
    subject: artifacts.map(name => ({ name, digest: { sha256: sha(`${name} bytes`) } })),
    predicate: { buildDefinition: { resolvedDependencies: [{ uri: 'git+https://example.invalid', digest: { gitCommit: SOURCE } }] } },
  })}\n`);
  const sums = () => fs.readdirSync(directory).filter(name => name !== checksums).sort()
    .map(name => `${sha(fs.readFileSync(path.join(directory, name)))}  ${name}\n`).join('');
  write(checksums, sums());
  return { directory, artifacts, checksums, provenance, write, resum: () => write(checksums, sums()) };
}

test('release assets: the plan lists an SBOM per artifact, provenance, notices, license and checksums', () => {
  const { artifacts, perArtifact, metadata } = releaseAssetNames();
  assert.equal(artifacts.length, 16);
  assert.deepEqual(perArtifact, artifacts.map(name => `${name}.spdx.json`));
  assert.deepEqual(metadata, [
    `PumasLibrary_${version}_Checksums_SHA256.txt`,
    `PumasLibrary_${version}_ThirdPartyNotices.txt`,
    `PumasLibrary_${version}_Provenance.jsonl`,
    'LICENSE.txt',
  ]);
});

test('release assets: a complete candidate passes and names its source', async t => {
  const { directory } = releaseFixture(t);
  const summary = await checkReleaseAssets(directory, { expectedSource: SOURCE });
  assert.deepEqual(summary, { assets: 36, artifacts: 16, source: SOURCE });
  await assert.rejects(checkReleaseAssets(directory, { expectedSource: 'b'.repeat(40) }), /names source a+, not b+/);
});

test('release assets: a missing SBOM or provenance, or a stale extra asset, is refused', async t => {
  const fixture = releaseFixture(t);
  fs.renameSync(path.join(fixture.directory, `${fixture.artifacts[0]}.spdx.json`), path.join(os.tmpdir(), `pumas-moved-${process.pid}.spdx.json`));
  await assert.rejects(checkReleaseAssets(fixture.directory), /Invalid release asset set\. Missing \[".*\.spdx\.json"\]/);
  fs.renameSync(path.join(os.tmpdir(), `pumas-moved-${process.pid}.spdx.json`), path.join(fixture.directory, `${fixture.artifacts[0]}.spdx.json`));
  fs.rmSync(path.join(fixture.directory, fixture.provenance));
  await assert.rejects(checkReleaseAssets(fixture.directory), /Missing \[".*_Provenance\.jsonl"\]/);
  fixture.write(fixture.provenance, 'x');
  fixture.write('PumasLibrary_0.0.1_Setup_Linux_x86_64.deb', 'stale');
  await assert.rejects(checkReleaseAssets(fixture.directory), /unexpected \["PumasLibrary_0\.0\.1_Setup_Linux_x86_64\.deb"\]/);
});

test('release assets: checksums cover every other asset with its current digest', async t => {
  const fixture = releaseFixture(t);
  fixture.write(fixture.artifacts[0], 'rebuilt bytes');
  await assert.rejects(checkReleaseAssets(fixture.directory), new RegExp(`Checksum mismatch for ${fixture.artifacts[0].replaceAll('.', '\\.')}`));
  const lines = fs.readFileSync(path.join(fixture.directory, fixture.checksums), 'utf8').split('\n').filter(Boolean);
  fixture.write(fixture.checksums, `${lines.slice(1).join('\n')}\n`);
  await assert.rejects(checkReleaseAssets(fixture.directory), /Checksums must cover every other asset/);
});

test('release assets: an SBOM or provenance that does not describe the artifact bytes is refused', async t => {
  const fixture = releaseFixture(t);
  fixture.write(fixture.artifacts[1], 'rebuilt bytes');
  fixture.resum();
  await assert.rejects(checkReleaseAssets(fixture.directory), /does not describe the bytes of/);

  const other = releaseFixture(t);
  const statement = JSON.parse(fs.readFileSync(path.join(other.directory, other.provenance), 'utf8'));
  statement.subject.pop();
  other.write(other.provenance, `${JSON.stringify(statement)}\n`);
  other.resum();
  await assert.rejects(checkReleaseAssets(other.directory), /subjects must be exactly the release artifacts/);
  other.write(other.provenance, `${JSON.stringify(statement)}\n${JSON.stringify(statement)}\n`);
  other.resum();
  await assert.rejects(checkReleaseAssets(other.directory), /must hold one in-toto v1 statement/);
});

/** A fake `gh` serving `directory` as one GitHub release's assets. */
function fakeGitHub(directory, tag, { tamper } = {}) {
  const assets = fs.readdirSync(directory).sort().map((name, id) => {
    const bytes = fs.readFileSync(path.join(directory, name));
    return { id, name, size: bytes.length, state: 'uploaded', digest: `sha256:${sha(bytes)}` };
  });
  const downloaded = [];
  const gh = args => {
    const route = args.at(-1);
    if (route.startsWith('repos/owner/repo/releases?')) {
      const page = Number(new URL(`https://example.invalid/${route}`).searchParams.get('page'));
      return JSON.stringify(page === 1 ? [{ tag_name: 'v0.0.0', assets: [] }, { tag_name: tag, draft: true, assets }] : []);
    }
    const asset = assets[Number(route.split('/').at(-1))];
    downloaded.push(asset.name);
    const bytes = fs.readFileSync(path.join(directory, asset.name));
    return asset.name === tamper ? Buffer.concat([bytes, Buffer.from(' ')]) : bytes;
  };
  return { assets, downloaded, gh };
}

test('release assets: a GitHub draft is checked by its stored digests without downloading artifacts', async t => {
  const fixture = releaseFixture(t);
  const work = () => {
    const parent = fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-gh-release-'));
    t.after(() => fs.rmSync(parent, { recursive: true, force: true }));
    return path.join(parent, 'metadata');
  };
  const options = gh => ({ expectedSource: SOURCE, repository: 'owner/repo', gh });
  const github = fakeGitHub(fixture.directory, 'v9.9.9');
  assert.deepEqual(await checkGitHubRelease('v9.9.9', work(), options(github.gh)), { assets: 36, artifacts: 16, source: SOURCE });
  assert.equal(github.downloaded.length, 20);
  assert.ok(github.downloaded.every(name => !fixture.artifacts.includes(name)));

  const tampered = fakeGitHub(fixture.directory, 'v9.9.9', { tamper: fixture.provenance });
  await assert.rejects(checkGitHubRelease('v9.9.9', work(), options(tampered.gh)), /does not match its GitHub digest/);

  const undigested = fakeGitHub(fixture.directory, 'v9.9.9');
  delete undigested.assets[0].digest;
  await assert.rejects(checkGitHubRelease('v9.9.9', work(), options(undigested.gh)), /has no SHA-256 digest/);
  assert.deepEqual(undigested.downloaded, []);
  await assert.rejects(checkGitHubRelease('v1.0.0', work(), options(github.gh)), /Expected one GitHub release for v1\.0\.0; found 0/);
});
