import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { fileURLToPath, URL } from 'node:url';
import { mkdtemp, mkdir, symlink, rm, writeFile, readFile, readdir, appendFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { build } from 'esbuild';
import {
  schemaType, generate, mergeOwnedContracts, ensureGenerated, inputFingerprint, generationInputs,
  inputsRecordName, checkDeterministic, writeGenerated,
} from './generate-desktop-contract.mjs';

/** Bundle generated decoders with their validators and import the module. */
async function importGeneratedContract(files) {
  const directory = await mkdtemp(join(tmpdir(), 'pumas-contract-decoders-'));
  try {
    for (const [name, text] of Object.entries(files)) await writeFile(join(directory, name), text);
    const bundled = await build({entryPoints:[join(directory, 'desktop-contract.js')], bundle:true, format:'esm', platform:'browser', write:false});
    return await import(`data:text/javascript;base64,${Buffer.from(bundled.outputFiles[0].text).toString('base64')}`);
  } finally { await rm(directory, {recursive:true,force:true}); }
}

test('bundled runtime helpers are identical across symlinked dependency workspaces', async () => {
  const workspace = await mkdtemp(join(tmpdir(), 'pumas-contract-workspace-'));
  try {
    await mkdir(join(workspace, 'node_modules'));
    await symlink(fileURLToPath(new URL('../node_modules/ajv', import.meta.url)), join(workspace, 'node_modules/ajv'), 'dir');
    const contract = {format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',
      schemas:{Text:{type:'string',minLength:1},Items:{type:'array',uniqueItems:true,items:{type:'object'}}}};
    const expected = await generate(contract);
    const relocated = await generate(contract, {runtimeRoot:workspace});
    assert.deepEqual(relocated, expected);
    assert.ok(!expected['desktop-contract.validators.js'].includes(workspace));
    assert.ok(!expected['desktop-contract.validators.js'].includes('node_modules/'));
    const validators = await import(`data:text/javascript;base64,${Buffer.from(relocated['desktop-contract.validators.js']).toString('base64')}`);
    assert.equal(validators.validateText(''), false);
    assert.equal(validators.validateItems([{a:1},{a:1}]), false);
    assert.equal(validators.validateItems([{a:1},{a:2}]), true);
  } finally { await rm(workspace, {recursive:true,force:true}); }
});

test('generated contract is independent of the invocation working directory', () => {
  const generator = new URL('./generate-desktop-contract.mjs', import.meta.url).href;
  const contract = {
    format:'pumas-desktop-contract-1', dialect:'http://json-schema.org/draft-07/schema#',
    schemas:{Text:{type:'string', minLength:1}},
  };
  const script = `import { generate } from ${JSON.stringify(generator)}; process.stdout.write(JSON.stringify(await generate(${JSON.stringify(contract)})));`;
  const outputs = ['../../', '../'].map(directory => {
    const result = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
      cwd:fileURLToPath(new URL(directory, import.meta.url)), encoding:'utf8', maxBuffer:4*1024*1024, timeout:30_000,
    });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  });
  assert.deepEqual(outputs[0], outputs[1]);
});

test('type projection preserves optional null and tagged alternatives', () => {
  assert.equal(schemaType({type:'object', required:['state'], properties:{state:{enum:['partial']}, progress:{type:['number','null']}}}), '{ "state": "partial"; "progress"?: number | null }');
});

test('type projection refuses unknown reachable schema constructs', () => {
  assert.throws(() => schemaType({type:'array',items:[{type:'string'}]}), /Unsupported/);
  assert.throws(() => schemaType({dynamicRef:'#anchor'}), /Unsupported/);
});

test('dictionary projection preserves readonly recursive references', () => {
  assert.equal(schemaType({type:'object', additionalProperties:{$ref:'#/definitions/JsonValue'}}),
    '{ readonly [key: string]: JsonValue }');
});

test('closed empty objects do not project as the non-nullish empty-object type', () => {
  assert.equal(schemaType({type:'object', additionalProperties:true}),
    '{ readonly [key: string]: unknown }');
  assert.equal(schemaType({type:'object', additionalProperties:false}),
    'Readonly<Record<string, never>>');
});

test('standalone validator preserves UTF8 byte bounds and closed shapes', async () => {
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Example:{type:'object',additionalProperties:false,required:['text'],properties:{text:{type:'string',pumasUtf8Max:4}}}}});
  const module = await import(`data:text/javascript;base64,${Buffer.from(files['desktop-contract.validators.js']).toString('base64')}`);
  assert.equal(module.validateExample({text:'éé'}), true);
  assert.equal(module.validateExample({text:'ééé'}), false);
  assert.equal(module.validateExample({text:'ok', extra:true}), false);
  assert.equal(module.validateExample({text:4}), false);
});

test('portable recovery paths reject unsafe prefixes and preserve Unicode bytes', async () => {
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Path:{type:'string',pumasPortablePath:true,pumasUtf8Max:4096}}});
  const module = await import(`data:text/javascript;base64,${Buffer.from(files['desktop-contract.validators.js']).toString('base64')}`);
  assert.equal(module.validatePath('llm/example/model'), true);
  assert.equal(module.validatePath('llm/例/模型'), true);
  for (const path of ['', '/absolute','../escape','folder/CON.gguf','folder\\file','folder/file.',`folder/${'é'.repeat(128)}`]) assert.equal(module.validatePath(path), false, path);
});

test('canonical text uses Unicode White_Space rather than JavaScript trim', async () => {
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Text:{type:'string',pumasCanonicalText:true}}});
  const module = await import(`data:text/javascript;base64,${Buffer.from(files['desktop-contract.validators.js']).toString('base64')}`);
  assert.equal(module.validateText('Name'), true);
  assert.equal(module.validateText('   '), false);
  assert.equal(module.validateText('\u0085Name'), false);
  assert.equal(module.validateText('\ufeffName'), true);
});

test('rejections report the failed rule and location without field values', async () => {
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Feed:{
    type:'object', additionalProperties:false, required:['events'],
    properties:{events:{type:'array',items:{type:'object',additionalProperties:false,required:['kind'],properties:{kind:{enum:['a','b']}}}}},
  }}});
  const contract = await importGeneratedContract(files);
  assert.deepEqual(contract.decodeFeed({events:[{kind:'secret-value'}]}), {status:'invalid', message:'Invalid desktop contract payload at /events/0/kind: must be equal to one of the allowed values.'});
  assert.deepEqual(contract.decodeFeed({events:[], extra_field:'secret-value'}), {status:'invalid', message:'Invalid desktop contract payload at /: unexpected field "extra_field".'});
  assert.deepEqual(contract.decodeFeed({events:[{kind:'a', get other() { return 1; }}]}), {status:'invalid', message:'Invalid desktop contract payload: Invalid property.'});
});

test('Torch default-adapter refinement requires the default to be offered', async () => {
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Options:{
    type:'object', pumasTorchDefaultAdapter:true,
    properties:{adapters:{type:'array',items:{type:'string'}},defaultAdapter:{type:'string'}},
    required:['adapters','defaultAdapter'],additionalProperties:false,
  }}});
  const module = await import(`data:text/javascript;base64,${Buffer.from(files['desktop-contract.validators.js']).toString('base64')}`);
  assert.equal(module.validateOptions({adapters:['none','flux2'],defaultAdapter:'flux2'}), true);
  assert.equal(module.validateOptions({adapters:['none'],defaultAdapter:'flux2'}), false);
  assert.equal(module.validateOptions({adapters:[],defaultAdapter:'none'}), false);
});

test('registered-link health refinement rejects contradictory counts and status', async () => {
  // Product invariant: every registered entry is classified exactly once.
  const files = await generate({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas:{Health:{
    type:'object', pumasLinkHealth:true,
    properties:{healthy_links:{type:'integer'},total_links:{type:'integer'},broken_links:{type:'array',items:{type:'string'}},status:{enum:['healthy','degraded']}},
    required:['healthy_links','total_links','broken_links','status'],additionalProperties:false,
  }}});
  const module = await import(`data:text/javascript;base64,${Buffer.from(files['desktop-contract.validators.js']).toString('base64')}`);
  const healthy = {healthy_links:2,total_links:2,broken_links:[],status:'healthy'};
  const degraded = {healthy_links:1,total_links:2,broken_links:['missing.gguf'],status:'degraded'};
  assert.equal(module.validateHealth(healthy),true);
  assert.equal(module.validateHealth(degraded),true);
  for (const value of [{...healthy,status:'degraded'},{...degraded,status:'healthy'},{...degraded,total_links:3},{...degraded,broken_links:null}]) {
    assert.equal(module.validateHealth(value),false);
  }
});

test('Electron-owned declarations merge with the backend export under one owner each', () => {
  const contract = (schemas) => ({format:'pumas-desktop-contract-1',dialect:'http://json-schema.org/draft-07/schema#',schemas});
  const merged = mergeOwnedContracts(contract({Backend:{type:'string'}}), [contract({Owned:{type:'boolean'}})]);
  assert.deepEqual(Object.keys(merged.schemas).sort(), ['Backend', 'Owned']);
  assert.throws(() => mergeOwnedContracts(contract({Same:{type:'string'}}), [contract({Same:{type:'string'}})]), /more than one owner/);
  assert.throws(() => mergeOwnedContracts(contract({}), [{...contract({}), format:'other'}]), /format/);
});

const toyContract = {format:'pumas-desktop-contract-1', dialect:'http://json-schema.org/draft-07/schema#', schemas:{Text:{type:'string', minLength:1}}};

/** A throwaway repository holding one file for every generation input. */
async function inputRepository() {
  const repository = await mkdtemp(join(tmpdir(), 'pumas-contract-inputs-'));
  for (const input of generationInputs) {
    const file = /\.[a-z]+$/.test(input) ? join(repository, input) : join(repository, input, 'input.txt');
    await mkdir(dirname(file), {recursive:true});
    await writeFile(file, `${input}\n`);
  }
  const vcs = args => {
    const result = spawnSync('git', ['-c', 'user.name=test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', ...args], {cwd:repository, encoding:'utf8'});
    assert.equal(result.status, 0, result.stderr);
  };
  vcs(['init', '-q']);
  vcs(['add', '.']);
  vcs(['commit', '-q', '-m', 'inputs']);
  return {repository, vcs};
}

test('ensure exports only when the recorded inputs differ from the checkout', async () => {
  const {repository, vcs} = await inputRepository();
  const directory = join(repository, 'generated');
  let exports = 0;
  const load = async () => { exports += 1; return toyContract; };
  try {
    // The output directory sits inside the repository, as it does for real, and is ignored.
    await writeFile(join(repository, '.gitignore'), '/generated/\n');
    vcs(['add', '.gitignore']);
    vcs(['commit', '-q', '-m', 'ignore output']);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load}), 'current');
    assert.equal(exports, 1);
    const record = JSON.parse(await readFile(join(directory, inputsRecordName), 'utf8'));
    assert.equal(record.inputs, inputFingerprint(repository));
    assert.deepEqual(Object.keys(record.outputs).sort(), ['desktop-contract.d.ts', 'desktop-contract.js', 'desktop-contract.validators.js']);

    // An uncommitted edit to an input is a new identity; once exported, it is current.
    await appendFile(join(repository, 'rust', 'input.txt'), 'edit\n');
    const edited = inputFingerprint(repository);
    assert.notEqual(edited, null);
    assert.notEqual(edited, record.inputs);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load}), 'current');
    assert.equal(exports, 2);

    // So is each further edit, and an untracked file among the inputs.
    await appendFile(join(repository, 'rust', 'input.txt'), 'again\n');
    assert.notEqual(inputFingerprint(repository), edited);
    const before = inputFingerprint(repository);
    await writeFile(join(repository, 'rust', 'new.rs'), 'fn added() {}\n');
    assert.notEqual(inputFingerprint(repository), before);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(exports, 3);

    // Committing the edits gives the identity of the clean commit.
    vcs(['add', '.']);
    vcs(['commit', '-q', '-m', 'edit']);
    assert.notEqual(inputFingerprint(repository), record.inputs);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load}), 'current');
    assert.equal(exports, 4);

    // Changed, missing or extra output files are regenerated, and extras removed.
    await appendFile(join(directory, 'desktop-contract.js'), '// edited\n');
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    await rm(join(directory, 'desktop-contract.d.ts'));
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    await writeFile(join(directory, 'renamed-output.js'), 'stale\n');
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.deepEqual((await readdir(directory)).sort(), [...Object.keys(record.outputs), inputsRecordName].sort());
    assert.equal(exports, 7);

    // Where the contract must have been generated earlier, a stale copy is an error.
    await appendFile(join(directory, 'desktop-contract.js'), '// edited\n');
    await assert.rejects(ensureGenerated({repository, directory, load, requireCurrent:true}), /not the contract generated for this checkout/);
    assert.equal(exports, 7);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load, requireCurrent:true}), 'current');
  } finally { await rm(repository, {recursive:true, force:true}); }
});

test('interrupted writes, links and nested repositories never leave stale output current', async () => {
  const {repository} = await inputRepository();
  const directory = join(repository, 'generated');
  let exports = 0;
  const load = async () => { exports += 1; return toyContract; };
  try {
    // A temporary file left by an interrupted writer is removed by the next write.
    await ensureGenerated({repository, directory, load});
    await writeFile(join(directory, 'desktop-contract.js.123.tmp'), 'partial');
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load}), 'current');
    // Writes stage beside the directory and leave nothing behind there.
    assert.deepEqual((await readdir(repository)).filter(name => name.startsWith('generated.staging-')), []);
    assert.equal(exports, 2);

    // An untracked file reached through a symbolic link is identified by the
    // bytes it resolves to, so editing the link target is a new input.
    const outside = await mkdtemp(join(tmpdir(), 'pumas-contract-link-'));
    try {
      await writeFile(join(outside, 'linked.schema.json'), '{}');
      let linked = true;
      try {
        await symlink(join(outside, 'linked.schema.json'), join(repository, 'electron', 'contracts', 'linked.schema.json'));
      } catch (error) {
        if (error.code !== 'EPERM') throw error;
        linked = false; // Windows without symbolic link privilege.
      }
      if (linked) {
        const before = inputFingerprint(repository);
        assert.notEqual(before, null);
        await writeFile(join(outside, 'linked.schema.json'), '{"edited":true}');
        assert.notEqual(inputFingerprint(repository), before);
        await rm(join(repository, 'electron', 'contracts', 'linked.schema.json'));
      }
    } finally { await rm(outside, {recursive:true, force:true}); }

    // Git does not report the contents of an untracked nested repository, so
    // its identity is unknown and every run exports instead of trusting a
    // record that edits inside it would not change.
    await mkdir(join(repository, 'rust', 'nested'));
    spawnSync('git', ['init', '-q'], {cwd:join(repository, 'rust', 'nested')});
    await writeFile(join(repository, 'rust', 'nested', 'lib.rs'), 'fn main() {}\n');
    assert.equal(inputFingerprint(repository), null);
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
    assert.equal(await ensureGenerated({repository, directory, load}), 'generated');
  } finally { await rm(repository, {recursive:true, force:true}); }
});

test('without a repository the contract is always exported again', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'pumas-contract-plain-'));
  let exports = 0;
  const load = async () => { exports += 1; return toyContract; };
  try {
    assert.equal(inputFingerprint(directory), null);
    await ensureGenerated({repository:directory, directory, load});
    await ensureGenerated({repository:directory, directory, load});
    assert.equal(exports, 2);
  } finally { await rm(directory, {recursive:true, force:true}); }
});

test('the determinism check rejects files that claim to be current but differ', async () => {
  const {repository} = await inputRepository();
  const directory = join(repository, 'generated');
  try {
    await checkDeterministic(toyContract, {repository, directory});
    await assert.rejects(checkDeterministic(toyContract, {repository, directory, requireCurrent:true}), /not the contract generated/);
    const files = await generate(toyContract);
    await writeGenerated(directory, {...files, 'desktop-contract.js':`${files['desktop-contract.js']}// stale\n`}, inputFingerprint(repository));
    await assert.rejects(checkDeterministic(toyContract, {repository, directory}), /claims to be current/);
    await writeGenerated(directory, files, inputFingerprint(repository));
    await checkDeterministic(toyContract, {repository, directory, requireCurrent:true});
  } finally { await rm(repository, {recursive:true, force:true}); }
});
