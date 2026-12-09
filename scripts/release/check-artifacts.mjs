#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { REVIEW_ID as vulnerabilityReview, checkVulnerabilityResults } from './dependency-audit.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const plan = JSON.parse(fs.readFileSync(path.join(root, 'scripts/release/artifact-plan.json')));
const version = JSON.parse(fs.readFileSync(path.join(root, 'package.json'))).version;
const checksumsFilename = plan.release_metadata.required
  .find(entry => entry.id === 'checksums').filename.replaceAll('{version}', version);
const platforms = { linux: 'linux', win: 'windows', mac: 'macos' };
// Variant tokens: `<os>` (full GUI+inference), `<os>-no-inference` (GUI without
// inference plugins), `headless-<os>` (inference-disabled RPC archives).
const headlessPlatforms = {
  'headless-linux': 'linux',
  'headless-macos': 'macos',
  'headless-windows': 'windows',
};
const osByTarget = new Map([
  ...plan.desktop_targets.map(target => [target.id, target.os]),
  ...(plan.headless_targets ?? []).map(target => [target.id, target.os]),
]);

function expectedNames(platform) {
  const wanted = plan.artifacts.filter(artifact => {
    if (platform === 'all' || platform === 'required') return true;
    const os = osByTarget.get(artifact.target);
    if (platform in platforms) {
      return os === platforms[platform] && (artifact.variant ?? 'full') === 'full';
    }
    if (platform.endsWith('-no-inference')) {
      const osKey = platform.replace(/-no-inference$/, '');
      return os === platforms[osKey] && artifact.variant === 'no-inference';
    }
    if (platform.startsWith('headless-inference-')) {
      const key = platform.replace('headless-inference-', 'headless-');
      return os === headlessPlatforms[key] && artifact.variant === 'headless-inference';
    }
    if (platform in headlessPlatforms) {
      return os === headlessPlatforms[platform] && artifact.variant === 'headless';
    }
    throw new Error(`Unknown platform: ${platform}`);
  });
  return wanted.map(artifact => artifact.filename.replaceAll('{version}', version)).sort();
}

// Required reviews (artifact-plan.json release_metadata.required_reviews) that
// CI produces as their own workflow artifact. The rest remain maintainer reviews.
export const reviewCheckers = {
  [vulnerabilityReview]: checkVulnerabilityResults,
};

export function checkReview(directory, review, options = {}) {
  if (!plan.release_metadata.required_reviews.includes(review)) throw new Error(`Unknown release review: ${review}`);
  const checker = reviewCheckers[review];
  if (!checker) throw new Error(`Release review ${review} has no automated producer; it is a maintainer review`);
  return checker(directory, options);
}

export function checkArtifacts(directory, platform) {
  const expected = expectedNames(platform);
  if (expected.length === 0) throw new Error(`Unknown platform: ${platform}`);
  // A packaging directory also contains unpacked application executables.
  // Only assembly inputs recurse: upload-artifact carries installers alone.
  const files = fs.readdirSync(directory, { recursive: ['all', 'required'].includes(platform), withFileTypes: true })
    .filter(entry => entry.isFile() && /\.(AppImage|deb|exe|dmg|zip|tar\.gz|tgz|crate)$/.test(entry.name))
    .map(entry => path.join(entry.parentPath, entry.name));
  const names = files.map(file => path.basename(file)).sort();
  if (JSON.stringify(names) !== JSON.stringify(expected)) {
    throw new Error(`Invalid installer set. Expected ${JSON.stringify(expected)}; found ${JSON.stringify(names)}`);
  }
  for (const file of files) if (fs.statSync(file).size === 0) throw new Error(`Empty installer: ${file}`);
  return files;
}

async function sha256(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

/** Every asset a release carries, as artifact-plan.json lists them. */
export function releaseAssetNames() {
  const artifacts = plan.artifacts.map(artifact => artifact.filename.replaceAll('{version}', version)).sort();
  const perArtifact = artifacts.flatMap(name => plan.release_metadata.per_artifact
    .map(entry => entry.filename.replaceAll('{artifact_filename}', name)));
  const metadata = plan.release_metadata.required.map(entry => entry.filename.replaceAll('{version}', version));
  return { artifacts, perArtifact, metadata };
}

/** Exactly the plan's assets, each nonempty with a SHA-256 digest. */
function checkAssetSet(inventory) {
  const { artifacts, perArtifact, metadata } = releaseAssetNames();
  const expected = [...artifacts, ...perArtifact, ...metadata].sort();
  const names = [...inventory.keys()].sort();
  const missing = expected.filter(name => !inventory.has(name));
  const unexpected = names.filter(name => !expected.includes(name));
  if (missing.length || unexpected.length) {
    throw new Error(`Invalid release asset set. Missing ${JSON.stringify(missing)}; unexpected ${JSON.stringify(unexpected)}`);
  }
  for (const [name, { size, sha256: digest }] of inventory) {
    if (!(size > 0)) throw new Error(`Empty release asset: ${name}`);
    if (!/^[0-9a-f]{64}$/.test(digest ?? '')) throw new Error(`Release asset ${name} has no SHA-256 digest`);
  }
}

/**
 * The release-artifact check over one inventory (`name -> {size, sha256}`):
 * exactly the plan's asset set, checksums over every other asset, one SBOM
 * per artifact bound to its bytes, and provenance naming every artifact's
 * digest and (when given) the source commit it was built from. `readText`
 * returns a metadata asset whose bytes the caller bound to its digest.
 */
function verifyReleaseInventory(inventory, readText, expectedSource) {
  checkAssetSet(inventory);
  const { artifacts } = releaseAssetNames();
  const names = [...inventory.keys()].sort();
  const digestOf = name => inventory.get(name).sha256;

  // The checksums file covers every other asset, each with its current digest.
  const covered = new Map();
  for (const line of readText(checksumsFilename).split('\n').filter(Boolean)) {
    const match = /^([0-9a-f]{64}) {2}(.+)$/.exec(line);
    if (!match || covered.has(match[2])) throw new Error(`Malformed or duplicate checksum line: ${JSON.stringify(line)}`);
    covered.set(match[2], match[1]);
  }
  const uncovered = names.filter(name => name !== checksumsFilename && !covered.has(name));
  const foreignSums = [...covered.keys()].filter(name => !inventory.has(name) || name === checksumsFilename);
  if (uncovered.length || foreignSums.length) {
    throw new Error(`Checksums must cover every other asset. Uncovered ${JSON.stringify(uncovered)}; foreign ${JSON.stringify(foreignSums)}`);
  }
  for (const [name, sha] of covered) {
    if (digestOf(name) !== sha) throw new Error(`Checksum mismatch for ${name}`);
  }

  // Each SBOM describes exactly its artifact's bytes.
  for (const artifact of artifacts) {
    for (const entry of plan.release_metadata.per_artifact) {
      const name = entry.filename.replaceAll('{artifact_filename}', artifact);
      if (entry.format !== 'spdx-json') throw new Error(`Unsupported per-artifact metadata format: ${entry.format}`);
      const document = JSON.parse(readText(name));
      if (document.spdxVersion !== 'SPDX-2.3' || document.SPDXID !== 'SPDXRef-DOCUMENT' || document.name !== artifact) {
        throw new Error(`${name} is not an SPDX 2.3 document for ${artifact}`);
      }
      const described = (document.relationships ?? [])
        .filter(relation => relation.spdxElementId === 'SPDXRef-DOCUMENT' && relation.relationshipType === 'DESCRIBES')
        .map(relation => document.packages?.find(pkg => pkg.SPDXID === relation.relatedSpdxElement));
      const bound = described.some(pkg => pkg?.checksums?.some(sum => sum.algorithm === 'SHA256' && sum.checksumValue === digestOf(artifact)));
      if (!bound) throw new Error(`${name} does not describe the bytes of ${artifact}`);
    }
  }

  // Provenance names every artifact by its digest, and no other subject.
  const provenanceName = plan.release_metadata.required.find(entry => entry.id === 'release-provenance').filename.replaceAll('{version}', version);
  const statements = readText(provenanceName).split('\n').filter(Boolean).map(line => JSON.parse(line));
  if (statements.length !== 1 || statements[0]._type !== 'https://in-toto.io/Statement/v1' || statements[0].predicateType !== 'https://slsa.dev/provenance/v1') {
    throw new Error(`${provenanceName} must hold one in-toto v1 statement with an SLSA v1 predicate`);
  }
  const [statement] = statements;
  const subjects = new Map((statement.subject ?? []).map(subject => [subject.name, subject.digest?.sha256]));
  if (subjects.size !== artifacts.length || artifacts.some(name => subjects.get(name) !== digestOf(name))) {
    throw new Error(`${provenanceName} subjects must be exactly the release artifacts with their digests`);
  }
  const commits = (statement.predicate?.buildDefinition?.resolvedDependencies ?? []).map(dependency => dependency.digest?.gitCommit).filter(Boolean);
  if (commits.length !== 1) throw new Error(`${provenanceName} must name exactly one source commit`);
  if (expectedSource && commits[0] !== expectedSource) {
    throw new Error(`${provenanceName} names source ${commits[0]}, not ${expectedSource}`);
  }
  return { assets: names.length, artifacts: artifacts.length, source: commits[0] };
}

/** The release-artifact check on a complete candidate or downloaded release directory. */
export async function checkReleaseAssets(directory, { expectedSource } = {}) {
  const entries = fs.readdirSync(directory, { withFileTypes: true });
  const foreign = entries.filter(entry => !entry.isFile()).map(entry => entry.name);
  if (foreign.length) throw new Error(`Release assets must be regular files; found ${JSON.stringify(foreign)}`);
  const inventory = new Map();
  for (const entry of entries) {
    const file = path.join(directory, entry.name);
    inventory.set(entry.name, { size: fs.statSync(file).size, sha256: await sha256(file) });
  }
  return verifyReleaseInventory(inventory, name => fs.readFileSync(path.join(directory, name), 'utf8'), expectedSource);
}

/**
 * The release-artifact check on a GitHub release, draft or published. Asset
 * digests are GitHub's own SHA-256 of each stored asset, so artifacts are not
 * downloaded. Metadata assets are downloaded into the new `workDirectory`
 * and must match their GitHub digests before they are read.
 */
export async function checkGitHubRelease(tag, workDirectory, { expectedSource, repository, gh = runGh } = {}) {
  // A draft has no tag URL, so its release is found in the full listing.
  const releases = [];
  for (let page = 1; ; page += 1) {
    const listed = JSON.parse(gh(['api', `repos/${repository}/releases?per_page=100&page=${page}`]));
    releases.push(...listed.filter(release => release.tag_name === tag));
    if (listed.length < 100) break;
  }
  if (releases.length !== 1) throw new Error(`Expected one GitHub release for ${tag}; found ${releases.length}`);
  const inventory = new Map();
  for (const asset of releases[0].assets) {
    if (inventory.has(asset.name)) throw new Error(`Duplicate release asset: ${asset.name}`);
    if (asset.state !== 'uploaded') throw new Error(`Release asset ${asset.name} is ${asset.state}, not uploaded`);
    inventory.set(asset.name, { size: asset.size, sha256: /^sha256:([0-9a-f]{64})$/.exec(asset.digest ?? '')?.[1] });
  }
  // Refuse a wrong asset set before downloading anything.
  checkAssetSet(inventory);
  const { artifacts } = releaseAssetNames();
  fs.mkdirSync(workDirectory);
  for (const asset of releases[0].assets.filter(asset => !artifacts.includes(asset.name))) {
    const file = path.join(workDirectory, asset.name);
    fs.writeFileSync(file, gh(['api', '-H', 'Accept: application/octet-stream', `repos/${repository}/releases/assets/${asset.id}`]), { flag: 'wx' });
    if (await sha256(file) !== inventory.get(asset.name).sha256) {
      throw new Error(`Downloaded ${asset.name} does not match its GitHub digest`);
    }
  }
  return verifyReleaseInventory(inventory, name => fs.readFileSync(path.join(workDirectory, name), 'utf8'), expectedSource);
}

function runGh(args) {
  return execFileSync('gh', args, { maxBuffer: 256 * 1024 * 1024 });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [directory, platform, output] = process.argv.slice(2);
  if (platform === 'release-assets') {
    // `check-artifacts.mjs DIR release-assets [EXPECTED_SOURCE]`: a complete candidate or downloaded release.
    // `check-artifacts.mjs gh-release:vX.Y.Z release-assets [EXPECTED_SOURCE]`: a GitHub draft or release.
    const tag = directory.startsWith('gh-release:') ? directory.slice('gh-release:'.length) : null;
    const summary = tag
      ? await checkGitHubRelease(tag, path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-release-')), 'metadata'), {
        expectedSource: output,
        repository: process.env.GH_REPO ?? 'MrScripty/Pumas-Library',
      })
      : await checkReleaseAssets(directory, { expectedSource: output });
    console.log(`Verified ${summary.assets} release assets for v${version} (${summary.artifacts} artifacts, each with its SBOM and provenance) from ${summary.source}`);
    process.exit(0);
  }
  if (plan.release_metadata.required_reviews.includes(platform)) {
    // `check-artifacts.mjs DIR <review> [EXPECTED_SOURCE]`: a candidate needs a passing review of its own source.
    const summary = checkReview(directory, platform, { expectedSource: output, requirePass: Boolean(output) });
    console.log(`Verified ${platform} for ${summary.source.commit}: ${summary.outcome}`);
    process.exit(0);
  }
  const files = checkArtifacts(directory, platform);
  if (output) {
    // Refuse stale output instead of mixing different build cohorts.
    fs.mkdirSync(output);
    const checksums = [];
    for (const file of files.sort()) {
      const name = path.basename(file);
      fs.copyFileSync(file, path.join(output, name), fs.constants.COPYFILE_EXCL);
      const hash = createHash('sha256');
      for await (const chunk of fs.createReadStream(path.join(output, name))) hash.update(chunk);
      checksums.push(`${hash.digest('hex')}  ${name}`);
    }
    fs.writeFileSync(path.join(output, checksumsFilename), `${checksums.join('\n')}\n`);
  }
  console.log(`Verified ${files.length} nonempty installers for ${platform} v${version}`);
}
