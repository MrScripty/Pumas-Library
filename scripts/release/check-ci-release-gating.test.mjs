import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const workflow = fs.readFileSync(path.join(root, '.github/workflows/build.yml'), 'utf8');
const versionTagGuard = "(github.ref_type == 'tag' && startsWith(github.ref_name, 'v')) || (github.event_name == 'workflow_dispatch' && inputs.build_candidates)";
const escapedVersionTagGuard = versionTagGuard.replaceAll(/[.*+?^${}()|[\]\\]/g, '\\$&');

test('ONNX graph gate rejects transitive download unification and linked runtime mode', () => {
  const check = spawnSync(process.env.PYTHON ?? (process.platform === 'win32' ? 'python' : 'python3'), ['-c', String.raw`
import importlib.util
spec = importlib.util.spec_from_file_location('features', 'scripts/release/check-dependency-features.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
for graph in (
    'ort v2.0.0-rc.12|api-24,load-dynamic,download-binaries',
    'ort-sys v2.0.0-rc.12|api-24,disable-linking,download-binaries',
    'ort v2.0.0-rc.12|api-24',
):
    try:
        module.check_ort_features(graph, 'transitive regression')
    except RuntimeError:
        pass
    else:
        raise AssertionError('unsafe graph accepted')
module.check_ort_features('ort v2.0.0-rc.12|api-24,load-dynamic\n\nort-sys v2.0.0-rc.12|api-24,disable-linking', 'accepted')
`], { cwd: root, encoding: 'utf8', timeout: 10_000 });
  assert.equal(check.status, 0, check.stderr || String(check.error));
});

test('Build runs for pull requests against every review base', () => {
  assert.match(workflow, /^  pull_request: \{\}$/m);
});

// Docs-only pull requests skip the heavy jobs (docs/DEVELOPMENT.md#pull-request-job-selection).
const docsGate = "needs.changes.outputs.code == 'true'";
const docsGateLine = new RegExp(`^    if: ${docsGate.replaceAll(/[.*+?^${}()|[\]\\]/g, '\\$&')}$`, 'm');
// Frontend-only pull requests also skip the Rust, native and llama.cpp jobs.
const rustGate = "needs.changes.outputs.rust == 'true'";
const rustGateLine = new RegExp(`^    if: ${rustGate.replaceAll(/[.*+?^${}()|[\]\\]/g, '\\$&')}$`, 'm');
// Two review jobs run on a pull request only for paths that can affect them.
const packageGate = "needs.changes.outputs.package == 'true'";
const arm64Gate = "needs.changes.outputs.arm64 == 'true'";
const rustJobs = new Set(['rust-quality', 'headless', 'torch-quality', 'llama-cpp-native-e2e']);
// Pull requests drop the macOS legs unless the changes job asks for them.
const macosExclude = `        exclude: \${{ fromJSON(needs.changes.outputs.macos == 'true' && '[]' || '[{"os":"macos-15"}]') }}\n`;

function job(name) {
  const markers = [...workflow.matchAll(/^  ([a-z][a-z0-9-]+):\n/gm)];
  const index = markers.findIndex(marker => marker[1] === name);
  assert.notEqual(index, -1, `Build workflow is missing job ${name}`);
  const start = markers[index].index;
  const end = markers[index + 1]?.index ?? workflow.length;
  return workflow.slice(start, end);
}

test('candidate-producing jobs require a version tag or explicit build-only dispatch', () => {
  for (const name of [
    'headless-rpc',
    'headless-inference',
    'build-rust',
    'rust-release-tests',
    'build-electron',
    'build-electron-no-inference',
    'windows-release',
    'windows-no-inference',
    'verify-launcher',
    'release-candidate',
  ]) {
    assert.match(job(name), new RegExp(`^    if: ${escapedVersionTagGuard}$`, 'm'));
  }
});

test('manual candidate dispatch is opt-in, source-pinned and cannot publish', () => {
  assert.match(workflow, /build_candidates:\n        description: .*\n        type: boolean\n        default: false/);
  assert.match(job('lint-workflows'), /EXPECTED_SOURCE: \$\{\{ inputs.expected_source \}\}/);
  assert.match(job('lint-workflows'), /re.fullmatch\('\[0-9a-f\]\{40\}', expected\).*expected != actual/);
  assert.match(workflow, /permissions:\n  contents: read/);
  assert.doesNotMatch(workflow, /contents: write|gh release|git tag|git push|create-release|publish: always/);
  assert.match(job('release-candidate'), /write-release-metadata.py release-candidate$/m);
  // The candidate passes the release-artifact check (asset set, checksums)
  // after its metadata is written.
  const candidate = job('release-candidate');
  const assetCheck = 'check-artifacts.mjs release-candidate release-assets\n';
  assert.ok(candidate.includes(assetCheck));
  assert.ok(candidate.indexOf('write-release-metadata.py') < candidate.indexOf(assetCheck));
  assert.ok(candidate.indexOf(assetCheck) < candidate.indexOf('name: release-candidate\n'));
  for (const name of ['review-inference-linux', 'torch-native-e2e']) {
    assert.ok(job(name).includes("github.event_name == 'workflow_dispatch' && !inputs.build_candidates"));
  }
});

test('release tests of every platform run beside the release build and gate the candidate', () => {
  const tests = job('rust-release-tests');
  const test = 'cargo test --locked --manifest-path rust/Cargo.toml --workspace --exclude pumas_rustler --profile ci-test --no-fail-fast';
  assert.ok(tests.includes(test));
  assert.match(tests, /^          - os: ubuntu-24.04\n          - os: macos-15\n          - os: windows-2025$/m);
  assert.match(tests, /^    needs: lint-workflows$/m);
  // Not after the release build: the profiles share no output.
  for (const name of ['build-rust', 'windows-release']) assert.doesNotMatch(job(name), /cargo test/);
  assert.match(job('release-candidate'), /^    needs: \[[^\]]*\brust-release-tests\b[^\]]*\]$/m);
});

test('manual source guard accepts only its exact Git commit', () => {
  const python = process.env.PYTHON ?? (process.platform === 'win32' ? 'python' : 'python3');
  const head = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: root, encoding: 'utf8' }).stdout.trim();
  const code = job('lint-workflows').match(/python - <<'PYTHON'\n([\s\S]*?)          PYTHON/)[1]
    .replace(/^          /gm, '');
  const different = (head[0] === 'a' ? 'b' : 'a') + head.slice(1);
  for (const [source, accepted] of [[head, true], ['', false], ['not-a-commit', false], [different, false]]) {
    const result = spawnSync(python, ['-c', code], {
      cwd: root, encoding: 'utf8', timeout: 10_000, env: { ...process.env, EXPECTED_SOURCE: source },
    });
    assert.equal(result.status === 0, accepted, result.stderr);
  }
});

test('no package bundles a runtime; Pumas installs ONNX Runtime at runtime', () => {
  for (const name of ['build-rust', 'windows-release']) {
    assert.match(job(name), /python scripts\/release\/stage-rpc\.py\n/);
  }
  // Headless archives package no runtime either: nothing stages, probes or
  // pins an ONNX Runtime library, anywhere in the workflow.
  assert.doesNotMatch(workflow, /onnx_runtime_stage\.py|onnx_runtime_probe\.py|onnx-runtime-pins|--runtime-dir|native-loader\.json/);
  const inference = job('headless-inference');
  assert.match(inference, /binary: pumas-rpc.exe/);
  assert.match(inference, /headless_inference_ci\.py --target \$\{\{ matrix\.target \}\} --output-dir/);
  assert.match(inference, /name: Verify untrained model lifecycle on ONNX Runtime installed by the packaged Pumas\n        timeout-minutes: 20/);
  assert.match(inference, /verify-packaged-onnx.py .*matrix.binary/);
  assert.match(job('torch-quality'), /python -m unittest -v test_inference_release test_release_metadata/);
});

test('shared quality jobs remain available to pull requests and ordinary pushes', () => {
  assert.doesNotMatch(job('lint-workflows'), /^    if:/m, 'lint-workflows runs for every trigger');
  for (const name of ['release-attribution', 'dependency-audit', 'rust-quality', 'headless', 'build-frontend', 'torch-quality', 'llama-cpp-native-e2e']) {
    // The only job condition is the path-based skip, never a version-tag gate.
    assert.match(job(name), rustJobs.has(name) ? rustGateLine : docsGateLine, name);
    // Nothing from lint-workflows, so no second wait for a runner behind it.
    assert.match(job(name), /^    needs: changes$/m, name);
  }
});

test('the changes job classifies pull requests from the merge base and fails closed', () => {
  const changes = job('changes');
  assert.doesNotMatch(changes, /^    (?:if|needs):/m, 'changes runs first, for every trigger');
  for (const output of ['code', 'rust', 'macos', 'package', 'arm64']) {
    assert.ok(changes.includes(`      ${output}: \${{ steps.classify.outputs.${output} }}\n`), output);
  }
  // Labels are read when the job runs, so a re-run sees a newly added ci:macos.
  assert.ok(changes.includes('PR_LABELS="$(gh api "repos/$REPOSITORY/pulls/$PR_NUMBER" --jq \'.labels[].name\')"\n'));
  assert.match(changes, /^      pull-requests: read$/m);
  // History for the merge base on pull requests; commits and trees only.
  assert.ok(changes.includes("fetch-depth: ${{ github.event_name == 'pull_request' && '0' || '1' }}\n"));
  assert.match(changes, /^          filter: blob:none$/m);
  // Event data reaches the script through the environment, never the shell text.
  assert.ok(changes.includes('BASE_SHA: ${{ github.event.pull_request.base.sha }}\n'));
  assert.ok(changes.includes('HEAD_SHA: ${{ github.event.pull_request.head.sha }}\n'));
  assert.ok(changes.includes('          python3 scripts/ci/classify_changes.py --event "$EVENT_NAME" --base "$BASE_SHA" --head "$HEAD_SHA"\n'));
  assert.match(changes, /set -euo pipefail/);
  assert.doesNotMatch(changes, /continue-on-error/);
  assert.ok(job('lint-workflows').includes('- run: python scripts/ci/test_classify_changes.py\n'));
});

test('every job a docs-only pull request could run is a docs check or gated on changes', () => {
  // Docs checks compile nothing and cover what a docs-only change can break.
  const docsChecks = new Set(['changes', 'lint-workflows']);
  const neverOnPullRequests = new Set([
    versionTagGuard,
    "(github.event_name == 'workflow_dispatch' && !inputs.build_candidates) || (github.ref_type == 'tag' && startsWith(github.ref_name, 'v'))",
  ]);
  // Job keys only; the `on:` block also has two-space keys such as `push:`.
  const jobsBlock = workflow.slice(workflow.indexOf('\njobs:\n'));
  const jobs = [...jobsBlock.matchAll(/^  ([a-z][a-z0-9-]+):\n/gm)].map(match => match[1]);
  assert.ok(jobs.includes('changes') && jobs.includes('release-candidate'));
  for (const name of jobs) {
    if (docsChecks.has(name)) continue;
    const body = job(name);
    const guard = body.match(/^    if: (.*)$/m)?.[1] ?? '';
    if (neverOnPullRequests.has(guard)) continue;
    const gated = [docsGate, rustGate, packageGate, arm64Gate].some(gate => guard === gate || guard.startsWith(`${gate} && (`));
    assert.ok(gated, `${name} runs on docs-only pull requests`);
    assert.match(body, /^    needs: (?:changes|\[changes, [^\]]*\])$/m, `${name} must need changes`);
  }
});

// Review jobs run for pull requests, the merged commit on main and ordinary
// manual dispatches, never for candidate runs.
const reviewGuard = "    if: needs.changes.outputs.package == 'true' && (github.event_name == 'pull_request' || (github.event_name == 'push' && github.ref == 'refs/heads/main') || (github.event_name == 'workflow_dispatch' && !inputs.build_candidates))\n";

test('review inference candidate is bounded, source-pinned and never publishes a release', () => {
  const review = job('review-inference-linux');
  assert.ok(review.includes(reviewGuard));
  assert.match(review, /^    needs: \[changes, release-attribution\]$/m);
  assert.match(review, /^    runs-on: ubuntu-24\.04$/m);
  assert.match(review, /^    timeout-minutes: 60$/m);
  assert.match(review, /ref: \$\{\{ github\.event\.pull_request\.head\.sha \|\| github\.sha \}\}/);
  assert.match(review, /persist-credentials: false/);
  assert.match(review, /EXPECTED_SOURCE_SHA: \$\{\{ github\.event\.pull_request\.head\.sha \|\| github\.sha \}\}/);
  assert.match(review, /test "\$\(git rev-parse HEAD\)" = "\$EXPECTED_SOURCE_SHA"/);
  assert.match(review, /CARGO_BUILD_JOBS: '1'/);
  assert.match(review, /ORT_SKIP_DOWNLOAD: '1'/);
  assert.match(review, /cargo fetch --locked --manifest-path rust\/Cargo\.toml/);
  assert.match(review, /headless_inference_ci\.py --target linux-x86_64 --output-dir/);
  assert.match(review, /check-artifacts\.mjs .* headless-inference-linux/);
  assert.match(review, /name: Verify extracted Pumas installs ONNX Runtime and runs an untrained synthetic ONNX graph\n        timeout-minutes: 20/);
  assert.match(review, /verify_synthetic_packaged_onnx\.py --candidate-dir .* --expected-source "\$EXPECTED_SOURCE_SHA"/);
  assert.ok(review.indexOf('verify_synthetic_packaged_onnx.py') < review.indexOf('uses: actions/upload-artifact@'));
  assert.match(review, /name: review-inference-linux-x86_64/);
  assert.match(review, /name: Preserve bounded review build and startup evidence\n        if: always\(\)/);
  assert.match(review, /name: review-inference-evidence-linux-x86_64/);
  assert.equal((review.match(/retention-days: 7/g) ?? []).length, 2);
  assert.doesNotMatch(review, /secrets\.|permissions:|pull_request_target|gh release|git push|CARGO_PROFILE_RELEASE_|RUSTFLAGS/);
  assert.doesNotMatch(job('release-candidate'), /review-inference/);
});

test('release builds and frontend artifact upload are guarded inside shared jobs', () => {
  const headless = job('headless');
  assert.match(headless, new RegExp(`Build inference-disabled release backend\\n        if: ${escapedVersionTagGuard}`));
  assert.match(headless, new RegExp(`Verify inference-disabled release backend\\n        if: ${escapedVersionTagGuard}`));

  const frontend = job('build-frontend');
  assert.match(
    frontend,
    new RegExp(`uses: actions/upload-artifact@[0-9a-f]{40}(?: # \\S+)?\\n        if: ${escapedVersionTagGuard}`),
  );
});

test('both renderer variants build and are checked on every trigger, apart from the packaging input', () => {
  const frontend = job('build-frontend');
  const steps = [
    // Vitest suites for the library-only replacements (frontend/vitest.library-only.config.ts).
    ['Test library-only renderer behavior', 'pnpm --dir frontend test:library-only'],
    ['Build library-only renderer', 'pnpm --dir frontend build:library-only --outDir "${{ runner.temp }}/frontend-library-only" --emptyOutDir'],
    ['Verify library-only renderer excludes inference plugins', 'node scripts/release/check-frontend-variant.mjs "${{ runner.temp }}/frontend-library-only" library-only'],
    ['Build default renderer', 'pnpm --dir frontend build'],
    ['Verify default renderer includes inference plugins', 'node scripts/release/check-frontend-variant.mjs frontend/dist default'],
  ];
  let previous = -1;
  for (const [name, run] of steps) {
    const step = `      - name: ${name}\n        run: ${run}\n`;
    assert.ok(frontend.includes(step), `${name} must run unguarded`);
    assert.ok(frontend.indexOf(step) > previous, `${name} is out of order`);
    previous = frontend.indexOf(step);
  }
  // The uploaded packaging input is the default renderer, never library-only.
  assert.match(frontend, /name: frontend-dist\n          path: frontend\/dist\//);
  assert.ok(previous < frontend.indexOf('uses: actions/upload-artifact@'));
});


const nativeQualification = fs.readFileSync(path.join(root, 'scripts/rust/native_qualification.py'), 'utf8');
const nativeShards = ['torch', 'default-features', 'inference-disabled'];

// Linux runs the Python suites here and every cargo test in rust-quality and headless.
// macOS runs every shard in one job, because its runners are scarce, and only
// when the changes job asks for it.
const nativeMatrix = '        os: [windows-2025]\n'
  + `        shard: [${nativeShards.join(', ')}]\n`
  + '        # Pull requests skip macOS unless the changes job asks for it.\n'
  + `        include: \${{ fromJSON(needs.changes.outputs.macos == 'true' && '[{"os":"ubuntu-24.04","shard":"torch"},{"os":"macos-15","shard":"all"}]' || '[{"os":"ubuntu-24.04","shard":"torch"}]') }}\n`;

test('every native shard runs on Windows and macOS, and its cargo tests on Linux elsewhere', () => {
  const native = job('torch-quality');
  assert.ok(native.includes(nativeMatrix));
  // A step for one shard runs in the macOS job too.
  for (const [line, shard, rest] of native.matchAll(/^.*?matrix\.shard == '([a-z-]+)'(.*)$/gm)) {
    if (line.includes("runner.os == 'Windows'")) continue;
    assert.ok(rest === " || matrix.shard == 'all'", `a ${shard} step skips the job that runs every shard`);
  }
  // The runner step skips only Linux and no shard; the shard picks its groups.
  assert.ok(native.includes(
    '      - name: Test native Rust behavior (${{ matrix.shard }})\n'
    + "        if: runner.os != 'Linux'\n"
    + '        run: python scripts/rust/native_qualification.py --shard ${{ matrix.shard }}\n',
  ));
  for (const shard of nativeShards) {
    assert.match(nativeQualification, new RegExp(`Group\\(\\s+"${shard}",`), shard);
  }
  // The Linux side: whole suites with no filter, so no native test is left out.
  const check = fs.readFileSync(path.join(root, 'scripts/rust/check.sh'), 'utf8');
  assert.match(check, /^  cargo test "\$\{workspace_args\[@\]\}" --features pumas-rpc\/test-support --no-fail-fast$/m);
  assert.match(check, /run_all\(\) \{[^}]*^  run_test$/m);
  assert.match(job('rust-quality'), /^      - run: \.\/scripts\/rust\/check\.sh$/m);
  for (const command of [
    'cargo test --locked --offline --manifest-path rust/Cargo.toml -p pumas-library --no-default-features --features s3,test-support --tests --no-fail-fast',
    'cargo test --locked --manifest-path rust/Cargo.toml -p pumas-library --no-default-features --no-fail-fast',
    'cargo test --locked --manifest-path rust/Cargo.toml -p pumas-rpc --no-default-features --features s3 --no-fail-fast',
  ]) {
    assert.ok(job('headless').includes(`run: ${command}\n`), command);
  }
});

test('native workspace custody and cleanup run on every native QA platform', () => {
  for (const filter of ['acquisition::workspace::tests', 'native_']) {
    assert.ok(nativeQualification.includes(`f("${filter}"),`), `${filter} must run without a host restriction`);
  }
});

test('headless owner identity checks include native Windows on ordinary PRs', () => {
  const native = job('torch-quality');
  assert.ok(native.includes(nativeMatrix));
  assert.match(native, rustGateLine, 'only the path-based skip gates native QA');
  // Only the shard that runs the Python suites selects it; no platform or release skip.
  assert.ok(native.includes(
    '      - name: Test native headless owner root identity\n'
    + "        if: matrix.shard == 'torch' || matrix.shard == 'all'\n"
    + '        working-directory: scripts/release\n'
    + '        run: python -m unittest -v test_headless_inference.OwnerContractTests\n',
  ), 'owner identity tests must run without a platform or release skip');
});

// A shell's final exit code must not mask a preceding failing test: native
// cargo runs go through the runner, which checks every exit status.
test('native cargo tests run only through the status-checking runner', () => {
  const native = job('torch-quality');
  assert.doesNotMatch(native, /run: cargo test/);
  assert.doesNotMatch(native, /shell: pwsh/);
  assert.match(nativeQualification, /if executed\.returncode != 0:/);
  assert.match(nativeQualification, /if listed\.returncode != 0:/);
});

test('completed RPC qualification has no persistent PR-specific publication gate', () => {
  assert.doesNotMatch(workflow, /github\.event\.pull_request\.number == 25/);
  assert.doesNotMatch(job('headless'), /package-rpc-qualification\.mjs|rpc-qualification\//);
});


test('cross-owner acquisition gates reject zero matches on every native host', () => {
  const native = job('torch-quality');
  for (const args of [
    '--package pumas-library --minimum 5',
    '--package pumas-library --no-default-features --features s3,hf-client --minimum 5',
    '--package pumas-rpc --features test-support --minimum 2',
    '--package pumas-rpc --no-default-features --features test-support --minimum 1',
  ]) {
    assert.ok(native.includes(`        run: python scripts/release/test-acquisition-integration.py ${args}\n`));
  }
});

test('release build commands never enable test-support, isolated-secrets or all-features', () => {
  for (const name of ['headless-rpc', 'build-rust', 'windows-release', 'windows-no-inference']) {
    for (const line of job(name).split('\n').filter(line => line.includes('cargo build'))) {
      assert.doesNotMatch(line, /--all-features|test-support|isolated-secrets/);
    }
  }
  const manager = fs.readFileSync(path.join(root, 'rust/crates/pumas-app-manager/Cargo.toml'), 'utf8');
  const rpc = fs.readFileSync(path.join(root, 'rust/crates/pumas-rpc/Cargo.toml'), 'utf8');
  assert.match(manager, /^default = \[\]$/m);
  assert.match(rpc, /^test-support = \["pumas-app-manager\?\/test-support"\]$/m);
  // S3 import ships in every release build; fixtures stay out of the defaults.
  assert.match(rpc, /^default = \["inference-plugins", "basalt", "s3"\]$/m);
});


test('release attribution is generated once per run, gates every trigger and feeds every artifact', () => {
  const attribution = job('release-attribution');
  assert.match(attribution, /^    needs: changes$/m);
  assert.match(attribution, docsGateLine, 'the license gate skips only docs-only pull requests');
  // Same source as its pull request consumer, review-inference-linux.
  assert.match(attribution, /ref: \$\{\{ github\.event\.pull_request\.head\.sha \|\| github\.sha \}\}/);
  assert.match(attribution, /^      - run: pnpm install --frozen-lockfile$/m);
  assert.match(attribution, /^      - run: cargo fetch --locked --manifest-path rust\/Cargo\.toml$/m);
  const generate = ['run: python scripts/release/generate-notices.py\n', 'run: python scripts/release/generate-notices.py --features s3\n'];
  const check = ['run: node scripts/release/check-attribution.cjs\n', 'run: node scripts/release/check-attribution.cjs --features s3\n'];
  for (const step of [...generate, ...check]) assert.ok(attribution.includes(step), step);
  const upload = attribution.indexOf('uses: actions/upload-artifact@');
  assert.ok([...generate, ...check].every(step => attribution.indexOf(step) < upload));
  assert.match(attribution.slice(upload), /name: release-attribution\n          path: build\/release-attribution\/\n          if-no-files-found: error/);

  // Each job that embeds, checks or publishes notices downloads the generated
  // collection before its first use; nothing reads a committed copy.
  const download = 'name: release-attribution\n          path: build/release-attribution\n';
  for (const [name, use] of [
    ['headless-rpc', 'make-headless-archive.py'],
    ['headless-inference', 'headless_inference_ci.py'],
    ['review-inference-linux', 'headless_inference_ci.py'],
    ['build-electron', 'electron-builder'],
    ['build-electron-no-inference', 'electron-builder'],
    ['windows-release', 'electron-builder'],
    ['windows-no-inference', 'electron-builder'],
    ['release-candidate', 'write-release-metadata.py'],
  ]) {
    const body = job(name);
    assert.match(body, /^    needs: \[[^\]]*\brelease-attribution\b[^\]]*\]$/m, name);
    assert.ok(body.includes(download), `${name} downloads the generated attribution`);
    assert.ok(body.indexOf(download) < body.indexOf(use), `${name} downloads before ${use}`);
  }
  assert.doesNotMatch(workflow, /docs\/release-attribution/);
});

test('dependency audit is advisory on reviews, blocking on candidates and feeds the release candidate', () => {
  const audit = job('dependency-audit');
  assert.match(audit, /^    needs: changes$/m);
  assert.match(audit, docsGateLine, 'the scan skips only docs-only pull requests');
  // D6: a failing scan never fails a review run, and always fails a candidate run.
  // The scan step, not the job, is advisory, so a review run's check stays green
  // and carries a warning instead of showing as failed.
  assert.doesNotMatch(audit, /^    continue-on-error:/m, 'the job itself never ignores a failure');
  const scan = audit.slice(audit.indexOf('Scan Rust, JavaScript and Python dependency inputs'));
  assert.match(scan, /^        id: scan$/m);
  assert.ok(scan.includes(`        continue-on-error: \${{ !(${versionTagGuard}) }}\n`));
  const report = audit.slice(audit.indexOf('Report an advisory scan failure'));
  assert.match(report, /^        if: steps\.scan\.outcome == 'failure'$/m);
  assert.match(report, /::warning /);
  assert.match(audit, /persist-credentials: false/);
  assert.doesNotMatch(audit, /secrets\.|permissions:|cargo install|pip install (?!--require-hashes)/);
  assert.match(audit, /pip install --require-hashes -r scripts\/dev\/pip-audit-python\.lock/);
  assert.match(audit, /cargo-deny\/releases\/download\/(\d+\.\d+\.\d+)\/cargo-deny-\1-x86_64-unknown-linux-musl\.tar\.gz/);
  assert.match(audit, /echo "[0-9a-f]{64} {2}\$tool_dir\/cargo-deny\.tar\.gz" \| sha256sum --check/);
  assert.ok(audit.includes('node scripts/release/dependency-audit.mjs run --output "${{ runner.temp }}/current-vulnerability-results"'));
  const upload = audit.slice(audit.indexOf('Upload current vulnerability results'));
  assert.match(upload, /^        if: always\(\)$/m);
  assert.match(upload, /^          name: current-vulnerability-results$/m);
  assert.match(upload, /if-no-files-found: error/);

  // The artifact name is the review the release plan requires.
  const plan = JSON.parse(fs.readFileSync(path.join(root, 'scripts/release/artifact-plan.json'), 'utf8'));
  assert.ok(plan.release_metadata.required_reviews.includes('current-vulnerability-results'));

  const candidate = job('release-candidate');
  assert.match(candidate, /^    needs: \[dependency-audit, /m);
  assert.match(candidate, /name: current-vulnerability-results\n/);
  const verify = 'check-artifacts.mjs "${{ runner.temp }}/current-vulnerability-results" current-vulnerability-results "${{ github.sha }}"';
  assert.ok(candidate.includes(verify));
  assert.ok(candidate.indexOf(verify) < candidate.indexOf('write-release-metadata.py'));
});

test('every checkout drops its credentials; no job pushes', () => {
  for (const file of ['build.yml', 'scorecard.yml']) {
    const text = fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8');
    // draft-release.yml is the single writer; it has its own contract below.
    assert.doesNotMatch(text, /git push|contents: write/, file);
    const checkouts = [...text.matchAll(/uses: actions\/checkout@[0-9a-f]{40} # \S+\n((?: {8,}.*\n)*)/g)];
    assert.ok(checkouts.length > 0, file);
    for (const [, block] of checkouts) assert.match(block, /persist-credentials: false/, file);
  }
});

test('Python versions come from a version file, never a floating literal', () => {
  assert.doesNotMatch(workflow, /python-version: /);
  const files = new Set([...workflow.matchAll(/python-version-file: (\S+)/g)].map(match => match[1]));
  assert.deepEqual([...files].sort(), ['.python-version', 'scripts/release/acceptance.python-version']);
  for (const file of files) {
    assert.match(fs.readFileSync(path.join(root, file), 'utf8'), /^\d+\.\d+\.\d+\n$/, `${file} pins an exact version`);
  }
  // The acceptance tooling needs os.waitid, which macOS CPython has from 3.13.
  assert.match(fs.readFileSync(path.join(root, 'scripts/release/acceptance.python-version'), 'utf8'), /^3\.(1[3-9]|[2-9]\d)\./);
  assert.match(fs.readFileSync(path.join(root, 'scripts/release/torch-managed-python-acceptance.py'), 'utf8'), /hasattr\(os, "waitid"\)/);
});

test('pushes to main run every gate a pull request runs', () => {
  const jobs = [...workflow.matchAll(/^  ([a-z][a-z0-9-]+):\n/gm)].map(match => match[1]);
  for (const name of jobs) {
    const guard = job(name).match(/^    if: (.*)$/m)?.[1];
    if (!guard || !guard.includes("github.event_name == 'pull_request'")) continue;
    assert.ok(guard.includes("(github.event_name == 'push' && github.ref == 'refs/heads/main')"), `${name} skips pushes to main`);
  }
});

test('the desktop contract is generated once per run and never committed', () => {
  // Build output: ignored, untracked, and with no per-consumer copies.
  assert.match(fs.readFileSync(path.join(root, '.gitignore'), 'utf8'), /^\/packages\/desktop-contract\/generated\/$/m);
  const tracked = spawnSync('git', ['ls-files', '--', 'packages/desktop-contract/generated'], { cwd: root, encoding: 'utf8' });
  if (tracked.status === 0) assert.equal(tracked.stdout, '', 'the generated desktop contract is committed');
  for (const consumer of ['electron', 'frontend']) {
    assert.ok(!fs.existsSync(path.join(root, consumer, 'src/generated')), `${consumer} keeps its own generated contract copy`);
  }

  // A job that must use the contract generated earlier fails instead of
  // silently exporting it again when its copy is not current.
  const requireCurrent = /^    env:\n(?:      .*\n)*      PUMAS_DESKTOP_CONTRACT_REQUIRE_CURRENT: '1'$/m;

  // build-frontend generates it before its first consumer, checks determinism
  // and hands the files to the packaging jobs.
  const frontend = job('build-frontend');
  assert.match(frontend, requireCurrent);
  const generate = frontend.indexOf('        run: pnpm --dir electron generate:desktop-contract\n');
  assert.ok(generate > frontend.indexOf('      - run: pnpm install --frozen-lockfile\n'));
  assert.ok(generate < frontend.indexOf('      - run: pnpm --dir frontend lint\n'));
  assert.match(frontend, /^      - run: pnpm --dir electron check:desktop-contract$/m);
  const artifact = 'generated-desktop-contract';
  // release-candidate collects installers with the pattern desktop-*.
  assert.ok(!artifact.startsWith('desktop-'));
  assert.match(frontend, new RegExp(`uses: actions/upload-artifact@[0-9a-f]{40}(?: # \\S+)?\\n        if: ${escapedVersionTagGuard}\\n        with:\\n          name: ${artifact}\\n          path: packages/desktop-contract/generated/\\n          if-no-files-found: error`));

  // Every other job that runs a frontend or Electron script downloads those
  // exact files before its first such script, so no packaging host compiles
  // the exporter, and it requires them to be current.
  const download = new RegExp(`uses: actions/download-artifact@[0-9a-f]{40}(?: # \\S+)?\\n        with:\\n          name: ${artifact}\\n          path: packages/desktop-contract/generated\\n`);
  // Any line, including inside a multi-line run block, that runs a frontend or
  // Electron script directly, through npm workspaces or through the launcher.
  const consumerScript = /pnpm (?:--dir|--filter) \.?\/?(?:frontend|electron)\b|npm run -w (?:frontend|electron)\b|launcher\.(?:sh|ps1)\b/;
  const consumers = [...workflow.matchAll(/^  ([a-z][a-z0-9-]+):\n/gm)].map(match => match[1])
    .filter(name => name !== 'build-frontend' && consumerScript.test(job(name)));
  assert.deepEqual(consumers.sort(), ['build-electron', 'build-electron-no-inference', 'verify-launcher', 'windows-no-inference', 'windows-release']);
  for (const name of consumers) {
    const body = job(name);
    assert.match(body, /^    needs: \[[^\]]*\bbuild-frontend\b[^\]]*\]$/m, name);
    assert.match(body, new RegExp(`^    if: ${escapedVersionTagGuard}$`, 'm'), `${name} runs only where the artifact is uploaded`);
    assert.match(body, requireCurrent, `${name} must not export the contract again`);
    const downloaded = body.search(download);
    assert.notEqual(downloaded, -1, `${name} downloads the generated desktop contract`);
    assert.ok(downloaded < body.search(consumerScript), `${name} downloads before its first frontend or Electron script`);
  }
});

test('only the draft-release workflow writes, and only to a draft of a successful tag build', () => {
  const draft = fs.readFileSync(path.join(root, '.github/workflows/draft-release.yml'), 'utf8');
  assert.match(draft, /^on:\n  workflow_run:\n    workflows: \[Build\]\n    types: \[completed\]\n\n/m);
  assert.match(draft, /^permissions:\n  contents: read\n/m);
  assert.match(draft, /github\.event\.workflow_run\.conclusion == 'success'/);
  assert.match(draft, /github\.event\.workflow_run\.event == 'push'/);
  assert.match(draft, /startsWith\(github\.event\.workflow_run\.head_branch, 'v'\)/);
  assert.equal([...draft.matchAll(/contents: write/g)].length, 1);
  // It never runs repository code, never pushes and never publishes.
  assert.doesNotMatch(draft, /actions\/checkout|git push|git tag|--draft=false|--latest|gh release edit|gh release delete|secrets\./);
  // The checksums file name comes from the artifact plan.
  const plan = JSON.parse(fs.readFileSync(path.join(root, 'scripts/release/artifact-plan.json'), 'utf8'));
  const checksums = plan.release_metadata.required.find((entry) => entry.id === 'checksums').filename;
  assert.equal(checksums, 'PumasLibrary_{version}_Checksums_SHA256.txt');
  assert.ok(draft.includes('sha256sum --check --strict "PumasLibrary_${TAG#v}_Checksums_SHA256.txt"'));
  assert.match(draft, /gh release create "\$TAG" --draft --verify-tag/);
  assert.match(draft, /already published; its assets are never replaced/);
  assert.ok(draft.indexOf('[ "$tagged" = "$SOURCE" ]') < draft.indexOf('gh release upload'));
  // After upload, the draft holds exactly the verified candidate's bytes, by
  // GitHub's stored SHA-256 of each asset.
  const assetSet = draft.indexOf('select(.draft and .tag_name == env.TAG) | .assets[] | "\\(.name) \\(.digest)"');
  assert.ok(assetSet > 0 && draft.indexOf('gh release upload') < assetSet);
  assert.ok(draft.includes(`sha256sum -- * | awk '{print $2 " sha256:" $1}' | sort`));
  assert.match(draft, /\[ "\$expected" != "\$actual" \]/);
});

test('pull requests skip the macOS native legs; every other trigger runs them', () => {
  assert.ok(job('torch-quality').includes(nativeMatrix));
  const llama = job('llama-cpp-native-e2e');
  assert.match(llama, /^        os: \[ubuntu-24\.04, windows-2025, macos-15\]$/m);
  assert.ok(llama.includes(macosExclude), 'llama.cpp must drop macOS only when the changes job says so');
  // An include entry would re-add an excluded macOS leg.
  assert.doesNotMatch(llama, /^        include:/m);
  assert.ok(llama.includes("VARIANT: ${{ runner.os == 'macOS' && 'metal' || 'cpu' }}\n"));
  assert.ok(llama.includes("DEVICE: ${{ runner.os == 'macOS' && 'gpu' || 'cpu' }}\n"));
  assert.ok(llama.includes("INSTALL_ONLY: ${{ runner.os == 'Windows' && '--install-only cuda-12' || '' }}\n"));
  // Candidate jobs never consult the changes job, so no release ships without macOS.
  for (const name of ['build-rust', 'rust-release-tests', 'build-electron', 'build-electron-no-inference', 'headless-rpc', 'headless-inference', 'release-candidate']) {
    assert.doesNotMatch(job(name), /needs\.changes/, name);
  }
});

test('only pull request runs are stopped; waiting builds of one branch collapse; tags and dispatches stand alone', () => {
  const block = workflow.match(/^concurrency:\n  group: \$\{\{ github\.workflow \}\}-\$\{\{ (.*) \}\}\n  cancel-in-progress: \$\{\{ (.*) \}\}$/m);
  assert.ok(block);
  // These expressions mean the same in JavaScript as in GitHub's language.
  const evaluate = (expression, github) => Function('github', `return ${expression.replaceAll('pull_request.number', 'pull_request?.number')}`)(github);
  const run = (event_name, ref, number) => ({
    event_name,
    ref,
    ref_name: ref.replace(/^refs\/(heads|tags|pull)\//, ''),
    ref_type: ref.startsWith('refs/tags/') ? 'tag' : 'branch',
    run_id: 7,
    event: number ? { pull_request: { number } } : {},
  });
  for (const [github, group, stops] of [
    [run('pull_request', 'refs/pull/12/merge', 12), 12, true],
    [run('push', 'refs/heads/main'), 'main', false],
    [run('push', 'refs/heads/dev/v0.10.0'), 'dev/v0.10.0', false],
    [run('push', 'refs/tags/v1.0.0'), 7, false],
    [run('workflow_dispatch', 'refs/heads/main'), 7, false],
  ]) {
    assert.equal(evaluate(block[1], github), group, `${github.event_name} ${github.ref}`);
    assert.equal(evaluate(block[2], github), stops, `${github.event_name} ${github.ref}`);
  }
});
