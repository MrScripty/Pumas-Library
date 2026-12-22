import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const source = fileURLToPath(new URL('../..', import.meta.url));
const directory = 'build/release-attribution/default';
const targets = ['x86_64-unknown-linux-gnu', 'aarch64-apple-darwin', 'x86_64-pc-windows-msvc'];
const baseInputs = ['rust/Cargo.lock', 'rust/Cargo.toml', 'rust/crates/pumas-core/Cargo.toml', 'rust/crates/pumas-rpc/Cargo.toml', 'rust/crates/pumas-app-manager/Cargo.toml', 'pnpm-lock.yaml', 'electron/package.json', 'frontend/package.json', 'rust/deny.toml'];
const pinned = 'scripts/release/licenses/crate-LICENSE';
const shippedImageInputs = [
  'frontend/public/community-tokens-icon.LICENSE.txt',
  'frontend/public/community-tokens-icon.png',
  'frontend/public/strata-icon.LICENSE.txt',
  'frontend/public/strata-icon.svg',
  'frontend/public/strata-icon-dark.svg',
];
const python = process.env.PYTHON || (process.platform === 'win32' ? 'python' : 'python3');
const hash = data => createHash('sha256').update(data).digest('hex');

test('bundled JPEG attribution retains IJG terms and exact wrapper provenance', () => {
  const result = spawnSync(python, ['-m', 'unittest', '-v', 'test_jpeg_attribution'],
    { cwd: path.join(source, 'scripts/release'), encoding: 'utf8', timeout: 30_000 });
  assert.equal(result.status, 0, result.stderr || String(result.error));
});

test('the generator license policy passes its Python unit tests', () => {
  const result = spawnSync(python, ['-m', 'unittest', '-v', 'test_attribution_policy'],
    { cwd: path.join(source, 'scripts/release'), encoding: 'utf8', timeout: 30_000 });
  assert.equal(result.status, 0, result.stderr || String(result.error));
});

// A generated default-profile collection for a synthetic checkout.
function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pumas-attribution-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const write = (name, data) => {
    const file = path.join(root, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, data);
  };
  const json = (name, value) => write(name, `${JSON.stringify(value, null, 2)}\n`);
  json('package.json', { version: '0.7.0' });
  const inputs = {};
  for (const name of baseInputs) {
    write(name, '{}\n');
    inputs[name] = hash('{}\n');
  }
  // The shipped marks and their notices, with their real bytes: the notices
  // are UTF-8 text with LF endings (one has a non-ASCII ©).
  for (const name of shippedImageInputs) {
    const data = fs.readFileSync(path.join(source, name));
    write(name, data);
    inputs[name] = hash(data);
  }
  // Pinned upstream texts keep their exact bytes, including CRLF line endings.
  const legal = 'Pinned upstream terms\r\nsecond line\r\n';
  write(pinned, legal);
  write(`${directory}/THIRD-PARTY-NOTICES.txt`, 'license text');
  const inventory = {
    schema_version: 1, release_version: '0.7.0', input_sha256: inputs, notices_sha256: hash('license text'),
    rust_profile: { package: 'pumas-rpc', default_features: true, features: [], targets },
    rust_dependencies: [{ name: 'crate', version: '1.0.0' }],
    packages: [{ name: 'crate', version: '1.0.0', license_declared: 'MIT', scope: 'Rust normal/build dependency, all desktop targets; conservative superset', texts: [] }],
    sources: [{ file: path.basename(pinned), sha256: hash(legal) }],
  };
  const save = () => json(`${directory}/inventory.json`, inventory);
  save();
  fs.copyFileSync(new URL('./check-attribution.cjs', import.meta.url), path.join(root, 'scripts/release/check-attribution.cjs'));
  fs.copyFileSync(path.join(source, '.gitattributes'), path.join(root, '.gitattributes'));
  const run = (features = []) => spawnSync(process.execPath, [path.join(root, 'scripts/release/check-attribution.cjs'),
    '--directory', path.join(root, directory.replace('default', features.length ? features[0] : 'default')),
    ...(features.length ? ['--features', ...features] : [])], { encoding: 'utf8' });
  return { root, run, write, inventory, save, legal };
}

test('attribution survives a Windows-style checkout with original legal bytes', t => {
  const { root, run, legal } = fixture(t);
  assert.equal(run().status, 0, run().stderr);
  const checkout = path.join(path.dirname(root), `${path.basename(root)}-checkout`);
  t.after(() => fs.rmSync(checkout, { recursive: true, force: true }));
  const git = (args, cwd = root) => {
    const result = spawnSync('git', args, { cwd, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
  };
  git(['init', '--quiet']);
  git(['-c', 'core.autocrlf=false', 'add', '.']);
  git(['-c', 'core.autocrlf=true', 'checkout-index', '--all', `--prefix=${checkout}/`]);
  const checked = spawnSync(process.execPath, [path.join(checkout, 'scripts/release/check-attribution.cjs')], { encoding: 'utf8' });
  assert.equal(checked.status, 0, checked.stderr);
  assert.equal(fs.readFileSync(path.join(checkout, pinned), 'utf8'), legal);
  for (const name of shippedImageInputs) {
    assert.deepEqual(fs.readFileSync(path.join(checkout, name)), fs.readFileSync(path.join(source, name)), name);
  }
});

test('checker asks for generation when the collection is missing or for another version', t => {
  const data = fixture(t);
  const checker = path.join(data.root, 'scripts/release/check-attribution.cjs');
  const generated = path.join(data.root, 'build');
  fs.renameSync(generated, `${generated}.moved`);
  for (const [args, command] of [[[], 'generate-notices.py$'], [['--features', 's3'], 'generate-notices.py --features s3$']]) {
    const result = spawnSync(process.execPath, [checker, ...args], { encoding: 'utf8' });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, new RegExp(`has not been generated in .*${command}`, 'm'));
  }
  fs.renameSync(`${generated}.moved`, generated);
  assert.equal(data.run().status, 0);
  data.inventory.release_version = '0.6.0';
  data.save();
  assert.match(data.run().stderr, /generated for 0\.6\.0, not 0\.7\.0; run python3 scripts\/release\/generate-notices\.py/);
});

test('checker rejects changed inputs, policy, pinned texts and notices', t => {
  const data = fixture(t);
  const rejectChange = (name, changed, pattern) => {
    const original = fs.readFileSync(path.join(data.root, name));
    data.write(name, changed);
    assert.match(data.run().stderr, pattern);
    data.write(name, original);
    assert.equal(data.run().status, 0);
  };
  rejectChange('rust/Cargo.lock', 'changed', /Stale release attribution: rust\/Cargo\.lock changed since generation/);
  rejectChange('pnpm-lock.yaml', 'changed', /Stale release attribution: pnpm-lock\.yaml/);
  // A changed license policy needs a fresh gate run, not the old collection.
  rejectChange('rust/deny.toml', '[licenses]\nallow = []\n', /Stale release attribution: rust\/deny\.toml/);
  rejectChange(pinned, 'altered terms', /Changed upstream license: crate-LICENSE/);
  rejectChange(`${directory}/THIRD-PARTY-NOTICES.txt`, 'edited notices', /Changed release notices/);
  delete data.inventory.input_sha256['rust/Cargo.lock'];
  data.save();
  assert.match(data.run().stderr, /Stale release attribution: rust\/Cargo\.lock/);
});

test('generated collections live under the ignored build output', () => {
  const checker = createRequire(import.meta.url)('./check-attribution.cjs');
  assert.equal(checker.attributionDirectory(), path.join(source, 'build/release-attribution/default'));
  assert.equal(checker.attributionDirectory(['s3']), path.join(source, 'build/release-attribution/s3'));
  assert.throws(() => checker.attributionDirectory(['other']), /Unsupported release attribution feature profile/);
  // The Python packaging and metadata scripts name the same location.
  const located = spawnSync(python, ['-c', 'import release_attribution as r, sys; print(r.directory(sys.argv[1], "default")); print(r.directory(sys.argv[1], "s3"))', source],
    { cwd: path.join(source, 'scripts/release'), encoding: 'utf8' });
  assert.equal(located.status, 0, located.stderr);
  assert.deepEqual(located.stdout.trim().split(/\r?\n/).map(item => path.resolve(item)),
    [checker.attributionDirectory(), checker.attributionDirectory(['s3'])]);
  const ignored = spawnSync('git', ['check-ignore', '--no-index', '-q', 'build/release-attribution/default/THIRD-PARTY-NOTICES.txt'], { cwd: source });
  assert.equal(ignored.status, 0, 'generated attribution must be ignored by Git');
  const tracked = spawnSync('git', ['ls-files', '--', 'docs/release-attribution', 'build/release-attribution'], { cwd: source, encoding: 'utf8' });
  assert.equal(tracked.stdout, '', 'generated attribution must not be committed');
});

test('S3 notices require the explicit feature profile and complete Rust closure', t => {
  const data = fixture(t);
  const s3 = directory.replace('default', 's3');
  fs.cpSync(path.join(data.root, directory), path.join(data.root, s3), { recursive: true });
  const save = () => data.write(`${s3}/inventory.json`, `${JSON.stringify(data.inventory, null, 2)}\n`);
  assert.match(data.run(['s3']).stderr, /feature profile mismatch/);
  data.inventory.rust_profile = { ...data.inventory.rust_profile, features: ['s3'] };
  save();
  assert.match(data.run(['s3']).stderr, /Incomplete Rust release attribution closure/);
  const notice = { name: 'aws-sdk-s3', version: '1.137.0', scope: 'Rust normal/build dependency, all desktop targets' };
  data.inventory.rust_dependencies.push({ name: notice.name, version: notice.version });
  data.inventory.packages.push(notice);
  save();
  assert.equal(data.run(['s3']).status, 0, data.run(['s3']).stderr);
  data.inventory.packages.pop();
  save();
  assert.match(data.run(['s3']).stderr, /Incomplete Rust release attribution closure/);
  data.inventory.packages.push(notice);
  data.inventory.rust_dependencies.push({ ...data.inventory.rust_dependencies[0] });
  save();
  assert.match(data.run(['s3']).stderr, /Incomplete Rust release attribution closure/);
});

test('generator refuses selected dependencies absent from metadata instead of omitting notices', t => {
  const data = fixture(t);
  const probe = `import importlib.util, pathlib, sys\nspec = importlib.util.spec_from_file_location('notices', sys.argv[1])\nmodule = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(module)\nmodule.LICENSES = pathlib.Path(sys.argv[2])\n(module.LICENSES / 'sources.json').write_text('[]')\ndef run(*args):\n if args[1] == 'metadata':\n  assert '--features' in args and 'pumas-rpc/s3' in args\n  return '{"packages": []}'\n return 'aws-sdk-s3 v1.137.0\\n'\nmodule.run = run\ntry:\n module.collect(('s3',))\nexcept ValueError as error:\n assert 'Incomplete Rust attribution closure' in str(error), str(error)\nelse:\n raise AssertionError('selected SDK was silently omitted')`;
  const result = spawnSync(python, ['-c', probe, path.join(source, 'scripts/release/generate-notices.py'), path.join(data.root, 'scripts/release/licenses')], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
});
