import { readFile, readdir, writeFile, mkdir, mkdtemp, rm, rename, stat, symlink } from 'node:fs/promises';
import { readFileSync, statSync } from 'node:fs';
import { fileURLToPath, URL } from 'node:url';
import { resolve, join, dirname, basename } from 'node:path';
import { tmpdir } from 'node:os';
import { setTimeout as delay } from 'node:timers/promises';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createRequire } from 'node:module';
import Ajv from 'ajv';
import standaloneCode from 'ajv/dist/standalone/index.js';
import { _ } from 'ajv/dist/compile/codegen/index.js';
import { build, transform } from 'esbuild';

const root = fileURLToPath(new URL('../../', import.meta.url));
const supported = new Set(['$schema', '$id', '$ref', 'title', 'description', 'definitions', 'type', 'properties', 'required', 'additionalProperties', 'items', 'anyOf', 'oneOf', 'allOf', 'enum', 'const', 'minimum', 'maximum', 'exclusiveMinimum', 'exclusiveMaximum', 'minLength', 'maxLength', 'pattern', 'minItems', 'maxItems', 'uniqueItems', 'minProperties', 'maxProperties', 'default', 'format']);
for (const keyword of ['pumasUtf8Max', 'pumasCatalogMap', 'pumasCatalogRow', 'pumasPartialOutcome', 'pumasCatalogSearch', 'pumasMutation', 'pumasStarted', 'pumasPortablePath', 'pumasCanonicalText', 'pumasLinkHealth', 'pumasConversionSetup', 'pumasTorchDefaultAdapter']) supported.add(keyword);

// Product wire refinements selected explicitly by the Rust export. AJV still
// owns all standard Draft7 behavior; none of these reinterpret schema keywords.
function addWireRefinements(ajv) {
  ajv.addKeyword({keyword:'pumasConversionSetup', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`(${data}.status === "failed") !== (${data}.error !== null)`);
  }});
  ajv.addKeyword({keyword:'pumasTorchDefaultAdapter', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`!Array.isArray(${data}.adapters) || !${data}.adapters.includes(${data}.defaultAdapter)`);
  }});
  ajv.addKeyword({keyword:'pumasLinkHealth', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`!Array.isArray(${data}.broken_links) || ${data}.healthy_links + ${data}.broken_links.length !== ${data}.total_links || (${data}.status === "healthy") !== (${data}.broken_links.length === 0)`);
  }});
  ajv.addKeyword({keyword:'pumasCanonicalText', type:'string', schemaType:'boolean', code(context) {
    const expression = /^\p{White_Space}|\p{White_Space}$/u;
    const pattern = context.gen.scopeValue('pattern', {ref:expression,code:_`new RegExp(${expression.source}, "u")`});
    context.fail(_`${context.data}.length === 0 || ${pattern}.test(${context.data})`);
  }});
  ajv.addKeyword({keyword:'pumasCatalogSearch', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`!Array.isArray(${data}.models) || ${data}.total_count < ${data}.models.length || new Set(${data}.models.map(model => model.id)).size !== ${data}.models.length`);
  }});
  ajv.addKeyword({keyword:'pumasMutation', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`(${data}.success === true && ${data}.error !== undefined) || (${data}.success === false && typeof ${data}.error !== "string")`);
  }});
  ajv.addKeyword({keyword:'pumasStarted', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`${data}.selectedArtifactId !== ${data}.artifactId`);
  }});
  ajv.addKeyword({keyword:'pumasPortablePath', type:'string', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`${data}.length === 0 || ${data}.includes(String.fromCharCode(92)) || /[:*?"<>|]/.test(${data}) || Array.from(${data}).some(letter => letter.codePointAt(0) < 32 || (letter.codePointAt(0) >= 127 && letter.codePointAt(0) <= 159)) || ${data}.split("/").some(component => { const stem = component.split(".")[0].replace(/[a-z]/g, letter => letter.toUpperCase()); return component.length === 0 || component === "." || component === ".." || /[. ]$/.test(component) || encodeURIComponent(component).replace(/%[0-9A-F]{2}/g,"x").length > 255 || ["CON","PRN","AUX","NUL","CONIN$","CONOUT$"].includes(stem) || /^(COM|LPT)[1-9]$/.test(stem); })`);
  }});
  ajv.addKeyword({keyword:'pumasUtf8Max', type:'string', schemaType:'number', code(context) {
    const {data,schema} = context;
    context.fail(_`encodeURIComponent(${data}).replace(/%[0-9A-F]{2}/g, "x").length > ${schema}`);
  }});
  ajv.addKeyword({keyword:'pumasCatalogMap', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`Object.entries(${data}).some(([key, value]) => value === null || typeof value !== "object" || key !== value.id)`);
  }});
  ajv.addKeyword({keyword:'pumasCatalogRow', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`${data}.integrity?.state === "duplicate" && (!Array.isArray(${data}.integrity.otherModelIds) || ${data}.integrity.count !== ${data}.integrity.otherModelIds.length + 1 || ${data}.integrity.count < 2 || ${data}.integrity.otherModelIds.includes(${data}.id) || new Set(${data}.integrity.otherModelIds).size !== ${data}.integrity.otherModelIds.length) || (${data}.artifact?.state === "partial" && (${data}.artifact.recovery === undefined) === (${data}.artifact.recoveryUnavailable === undefined))`);
  }});
  ajv.addKeyword({keyword:'pumasPartialOutcome', type:'object', schemaType:'boolean', code(context) {
    const {data} = context;
    context.fail(_`!(((${data}.action === "resume" || ${data}.action === "recover") && ${data}.success === true && typeof ${data}.download_id === "string" && ${data}.download_id.length > 0 && ${data}.status === "queued" && ${data}.reason_code === null && ${data}.error === null) || (${data}.action === "attach" && ${data}.success === true && typeof ${data}.download_id === "string" && ${data}.download_id.length > 0 && ["queued","downloading","pausing","cancelling"].includes(${data}.status) && ${data}.reason_code === null && ${data}.error === null) || (${data}.action === "none" && ${data}.success === false && typeof ${data}.error === "string" && ((${data}.download_id === null && ${data}.status === null && !["already_completed","already_cancelled","resume_rejected"].includes(${data}.reason_code) && ${data}.reason_code !== null) || (typeof ${data}.download_id === "string" && ${data}.download_id.length > 0 && ((${data}.status === "completed" && ${data}.reason_code === "already_completed") || (${data}.status === "cancelled" && ${data}.reason_code === "already_cancelled") || (["paused","error"].includes(${data}.status) && ${data}.reason_code === "resume_rejected")))))) || (${data}.recovery_unavailable !== undefined && !(${data}.success === false && ${data}.reason_code === "recovery_unavailable" && ${data}.error === ${data}.recovery_unavailable?.message))`);
  }});
}

/** Project representation only; AJV owns all runtime JSON Schema semantics. */
export function schemaType(schema) {
  if (schema === true) return 'unknown';
  if (schema === false) return 'never';
  for (const key of Object.keys(schema)) {
    if (!supported.has(key)) throw new Error(`Unsupported schema construct: ${key}`);
  }
  if (schema.format !== undefined) throw new Error(`Unsupported format vocabulary: ${schema.format}`);
  for (const [keyword, value] of Object.entries(schema)) {
    if (keyword.startsWith('pumas') && keyword !== 'pumasUtf8Max' && value !== true) throw new Error(`Unsupported refinement mode: ${keyword}`);
  }
  if (schema.pumasUtf8Max !== undefined && (!Number.isSafeInteger(schema.pumasUtf8Max) || schema.pumasUtf8Max < 1)) throw new Error('Invalid UTF8 bound');
  if (schema.$ref) {
    if (!/^#\/definitions\/[A-Za-z][A-Za-z0-9_]*$/.test(schema.$ref)) throw new Error('Unsupported schema reference');
    return schema.$ref.split('/').at(-1);
  }
  if ('const' in schema) return JSON.stringify(schema.const);
  if (schema.enum) {
    if (schema.enum.some(value => value !== null && typeof value === 'object')) throw new Error('Unsupported structured enum type');
    return schema.enum.map(value => JSON.stringify(value)).join(' | ');
  }
  for (const [keyword, operator] of [['anyOf', ' | '], ['oneOf', ' | '], ['allOf', ' & ']]) {
    if (schema[keyword]) {
      if (schema.properties || schema.items) throw new Error('Unsupported combined structural type');
      return schema[keyword].map(value => `(${schemaType(value)})`).join(operator);
    }
  }
  if (Array.isArray(schema.type)) return schema.type.map(type => schemaType({...schema, type})).join(' | ');
  switch (schema.type) {
    case 'null': return 'null';
    case 'boolean': return 'boolean';
    case 'number': case 'integer': return 'number';
    case 'string': return 'string';
    case 'array':
      if (!schema.items || Array.isArray(schema.items)) throw new Error('Unsupported array shape');
      return `ReadonlyArray<${schemaType(schema.items)}>`;
    case 'object': {
      const fields = Object.entries(schema.properties ?? {}).map(([name, field]) => `${JSON.stringify(name)}${schema.required?.includes(name) ? '' : '?'}: ${schemaType(field)}`);
      if (schema.additionalProperties && typeof schema.additionalProperties === 'object') {
        if (fields.length) throw new Error('Unsupported mixed dictionary and named properties');
        // An index signature also permits recursive JSON aliases; Record's
        // mapped-type indirection makes those aliases illegal in TypeScript.
        return `{ readonly [key: string]: ${schemaType(schema.additionalProperties)} }`;
      }
      if (!fields.length && schema.additionalProperties === false) return 'Readonly<Record<string, never>>';
      // A free-form JSON object (for example `HashMap<String, Value>`).
      if (!fields.length && schema.additionalProperties === true) return '{ readonly [key: string]: unknown }';
      return `{ ${fields.join('; ')} }`;
    }
    default: throw new Error('Unsupported unclassified schema');
  }
}

/**
 * Add contracts owned by Electron (payloads Electron main publishes to the
 * renderer) to the backend's exported contract. Each declaration has exactly
 * one owner, so a name defined by both sources is an error.
 */
export function mergeOwnedContracts(backend, owned) {
  const schemas = {...backend.schemas};
  for (const contract of owned) {
    if (contract.format !== backend.format || contract.dialect !== backend.dialect) throw new Error('Unsupported owned contract format/dialect');
    for (const [name, schema] of Object.entries(contract.schemas ?? {})) {
      if (Object.hasOwn(schemas, name)) throw new Error(`Contract declaration ${name} has more than one owner`);
      schemas[name] = schema;
    }
  }
  return {...backend, schemas};
}

async function electronOwnedContracts() {
  const directory = resolve(root, 'electron/contracts');
  const names = (await readdir(directory)).filter(name => name.endsWith('.schema.json')).sort();
  return Promise.all(names.map(async name => JSON.parse(await readFile(resolve(directory, name), 'utf8'))));
}

export async function generate(contract, { runtimeRoot = resolve(root, 'electron') } = {}) {
  if (contract.format !== 'pumas-desktop-contract-1' || contract.dialect !== 'http://json-schema.org/draft-07/schema#') throw new Error('Unsupported contract format/dialect');
  const ajv = new Ajv({strict: true, strictTypes: false, validateFormats: false, code: {source: true, esm: true}, allErrors: false});
  addWireRefinements(ajv);
  const types = new Map();
  const exports = {};
  for (const [name, schema] of Object.entries(contract.schemas).sort(([a], [b]) => a.localeCompare(b))) {
    if (!/^[A-Z][A-Za-z0-9_]*$/.test(name)) throw new Error('Unsupported declaration name');
    types.set(name, schemaType(schema));
    for (const [definition, value] of Object.entries(schema.definitions ?? {})) {
      if (!/^[A-Z][A-Za-z0-9_]*$/.test(definition)) throw new Error('Unsupported definition name');
      const type = schemaType(value);
      if (types.has(definition) && types.get(definition) !== type) throw new Error(`Conflicting definition ${definition}`);
      types.set(definition, type);
    }
    ajv.addSchema(schema, name);
    exports[`validate${name}`] = name;
  }
  // Give bundled AJV helpers stable virtual names. Physical package locations
  // may point into another worktree or a package-manager store through symlinks.
  // Neither those paths nor the invocation directory belong in the output,
  // which every checkout and platform must reproduce byte for byte.
  const runtimeRequire = createRequire(resolve(runtimeRoot, 'package.json'));
  const runtimePlugin = {
    name: 'portable-contract-runtime',
    setup(builder) {
      builder.onResolve({filter: /^ajv\/dist\/runtime\//}, args => ({
        path: args.path, namespace: 'contract-runtime',
        pluginData: {filename: runtimeRequire.resolve(args.path)},
      }));
      builder.onResolve({filter: /.*/, namespace: 'contract-runtime'}, args => ({
        path: args.path, namespace: 'contract-runtime',
        pluginData: {filename: createRequire(args.pluginData.filename).resolve(args.path)},
      }));
      builder.onLoad({filter: /.*/, namespace: 'contract-runtime'}, async args => ({
        contents: await readFile(args.pluginData.filename, 'utf8'), loader: 'js', pluginData: args.pluginData,
      }));
    },
  };
  const compiled = await build({absWorkingDir:root, stdin:{contents:standaloneCode(ajv, exports), resolveDir:resolve(root,'electron'), sourcefile:'desktop-contract.validators.js'}, plugins:[runtimePlugin], bundle:true, platform:'browser', format:'esm', write:false, target:'es2022'});
  const hash = createHash('sha256').update(JSON.stringify(contract)).digest('hex');
  const banner = `// Generated from the pumas-rpc contract export and electron/contracts; SHA256 ${hash}. DO NOT EDIT.\n`;
  const names = Object.keys(contract.schemas).sort();
  const typeDeclarations = [...types].sort(([a],[b])=>a.localeCompare(b)).map(([name,type])=>`export type ${name} = ${type};`).join('\n') + `\n
export type DecodeOutcome<T> = { readonly status: 'valid'; readonly value: T } | { readonly status: 'invalid' | 'unsupported' | 'unavailable'; readonly message: string };
`;
  const wrapperDeclarations = names.map(name => `export declare function decode${name}(input: unknown): DecodeOutcome<${name}>;`).join('\n');
  const wrappers = names.map(name => `export function decode${name}(input: unknown): DecodeOutcome<${name}> { return decode(input, validate${name}); }`).join('\n');
  const source = `import { ${names.map(name => `validate${name}`).join(', ')} } from './desktop-contract.validators.js';\n` + typeDeclarations + `

class InvalidJsonRepresentation extends Error {}

function copyJson(value: unknown, ancestors: Set<object>, budget: { remaining: number }): unknown {
  if (--budget.remaining < 0) throw new InvalidJsonRepresentation('Oversized value');
  if (value === null || typeof value === 'string' || typeof value === 'boolean') return value;
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value !== 'object' || ancestors.has(value)) throw new InvalidJsonRepresentation('Invalid JSON value');
  ancestors.add(value);
  if (Object.getOwnPropertySymbols(value).length !== 0) throw new InvalidJsonRepresentation('Invalid symbol property');
  const descriptors = Object.getOwnPropertyDescriptors(value);
  const entries = Object.entries(descriptors).filter(([key]) => !(Array.isArray(value) && key === 'length'));
  if (Array.isArray(value) && (entries.length !== value.length || entries.some(([key]) => !/^(0|[1-9][0-9]*)$/.test(key)))) throw new InvalidJsonRepresentation('Invalid array properties');
  const result: Record<string, unknown> | unknown[] = Array.isArray(value) ? [] : Object.create(null) as Record<string, unknown>;
  for (const [key, descriptor] of entries) {
    if (!descriptor.enumerable || !('value' in descriptor)) throw new InvalidJsonRepresentation('Invalid property');
    Object.defineProperty(result, key, {value:copyJson(descriptor.value, ancestors, budget), enumerable:true, writable:false, configurable:false});
  }
  ancestors.delete(value);
  return Object.freeze(result);
}

type ValidationError = { readonly instancePath?: string; readonly keyword?: string; readonly message?: string; readonly params?: { readonly additionalProperty?: unknown } };

// The reason names the failed rule, its location and any unexpected field
// name. It never includes a field's value.
function rejectionReason(validate: (value: unknown) => boolean): string {
  const error = (validate as { errors?: ReadonlyArray<ValidationError> | null }).errors?.[0];
  if (!error) return 'Invalid desktop contract payload.';
  const field = error.params?.additionalProperty;
  const rule = error.keyword === 'additionalProperties' && typeof field === 'string'
    ? \`unexpected field \${JSON.stringify(field.slice(0, 64))}\`
    : error.message ?? error.keyword ?? 'rejected';
  return \`Invalid desktop contract payload at \${error.instancePath || '/'}: \${rule}.\`.slice(0, 512);
}

function decode<T>(input: unknown, validate: (value: unknown) => boolean): DecodeOutcome<T> {
  try {
    const value = copyJson(input, new Set(), {remaining: 1_000_000});
    if (!validate(value)) return {status:'invalid', message:rejectionReason(validate)};
    // The generated complete validator establishes this representation.
    return {status:'valid', value:value as T};
  } catch (error) {
    const reason = error instanceof InvalidJsonRepresentation ? \`: \${error.message}\` : '';
    return {status:'invalid', message:\`Invalid desktop contract payload\${reason}.\`};
  }
}
${wrappers}\n`;
  // Ship JavaScript with declarations rather than TypeScript source: Electron's
  // tsc build (rootDir ./src) cannot compile a source file from another package.
  const decoders = await transform(source, {loader:'ts', format:'esm', target:'es2022', sourcefile:'desktop-contract.ts'});
  return {
    'desktop-contract.js':banner+decoders.code,
    'desktop-contract.d.ts':banner+typeDeclarations+'\n'+wrapperDeclarations+'\n',
    'desktop-contract.validators.js':banner+compiled.outputFiles[0].text,
  };
}

/** Directory of the shared workspace package both desktop consumers import. */
export const generatedDirectory = resolve(root, 'packages/desktop-contract/generated');

/**
 * Records which inputs produced the files beside it. It is not hidden so CI
 * artifact uploads carry it with the files it describes.
 */
export const inputsRecordName = 'desktop-contract.inputs.json';
const inputsRecordFormat = 'pumas-desktop-contract-inputs-2';

/**
 * Repository paths whose content determines the generated files: the Rust
 * export (every crate, Cargo.lock and the toolchain), the Electron-owned
 * schemas, this generator, and the locked AJV and esbuild versions.
 */
export const generationInputs = ['rust', 'rust-toolchain.toml', 'electron/contracts', 'electron/scripts/generate-desktop-contract.mjs', 'pnpm-lock.yaml'];

/**
 * Set in CI jobs that must use the contract generated earlier in the run:
 * there, `--ensure` and `--check` fail instead of exporting again when the
 * generated directory is not current for the checkout.
 */
export const requireCurrentVariable = 'PUMAS_DESKTOP_CONTRACT_REQUIRE_CURRENT';

const sha256 = content => createHash('sha256').update(content).digest('hex');

/**
 * Identity of the generation inputs, or null when it cannot be established
 * (no Git repository or a missing input), which always means "export again".
 * It combines the committed Git object ids with any uncommitted change to the
 * inputs (the binary diff against HEAD and the bytes of untracked files), so
 * a dirty tree is recorded too and regenerates only when it changes again.
 * Git object ids do not depend on checkout line endings, so a clean Windows
 * or macOS checkout of a commit agrees with the Linux job that generated the
 * files.
 */
export function inputFingerprint(repository = root) {
  const run = args => spawnSync('git', ['-C', repository, ...args], {
    maxBuffer:512*1024*1024, env:{...process.env, GIT_OPTIONAL_LOCKS:'0'},
  });
  const succeeded = result => !result.error && result.status === 0;
  const committed = run(['rev-parse', ...generationInputs.map(input => `HEAD:${input}`)]);
  const changed = run(['diff', '--no-ext-diff', '--no-textconv', '--no-color', '--binary', '--full-index', 'HEAD', '--', ...generationInputs]);
  const untracked = run(['ls-files', '-z', '--others', '--exclude-standard', '--', ...generationInputs]);
  if (![committed, changed, untracked].every(succeeded)) return null;
  const hash = createHash('sha256').update(`${inputsRecordFormat}\n`).update(committed.stdout).update('\0').update(changed.stdout);
  for (const name of untracked.stdout.toString('utf8').split('\0').filter(Boolean).sort()) {
    let content;
    try {
      // A symbolic link is hashed by the bytes it resolves to, which is what
      // the build reads. Git lists an untracked nested repository as a single
      // directory entry whose contents it does not report, so its identity is
      // unknown and the contract is exported every time.
      const path = join(repository, name);
      if (!statSync(path).isFile()) return null;
      content = readFileSync(path);
    } catch {
      return null;
    }
    hash.update(`\0${name}\0${sha256(content)}`);
  }
  return hash.digest('hex');
}

/** Rename, retrying briefly where Windows reports a target held open by a scanner. */
async function renameInto(source, target) {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await rename(source, target);
    } catch (error) {
      if (attempt >= 5 || !['EPERM', 'EBUSY', 'EACCES'].includes(error.code)) throw error;
      await delay(100 * (attempt + 1));
    }
  }
}

/**
 * Whether `directory` holds exactly the output recorded for `inputs`: the
 * record names these inputs, every recorded file still has its recorded
 * bytes, and nothing else is there.
 */
export async function isCurrent(directory, inputs) {
  if (inputs === null) return false;
  let record;
  try {
    record = JSON.parse(await readFile(join(directory, inputsRecordName), 'utf8'));
  } catch {
    return false;
  }
  if (record?.format !== inputsRecordFormat || record.inputs !== inputs) return false;
  const names = Object.keys(record.outputs ?? {}).sort();
  if (names.length === 0) return false;
  const present = (await readdir(directory)).filter(name => name !== inputsRecordName).sort();
  if (JSON.stringify(present) !== JSON.stringify(names)) return false;
  for (const name of names) {
    const text = await readFile(join(directory, name), 'utf8').catch(() => null);
    if (text === null || sha256(text) !== record.outputs[name]) return false;
  }
  return true;
}

/**
 * Write generated files, then their inputs record, and remove anything else.
 * The record is removed first, and each file is written in a private staging
 * directory beside `directory` (same volume) and renamed into place, so an
 * interrupted or concurrent write never leaves a partial file, a stray
 * temporary file, or files that claim to be current. Unchanged files are not
 * rewritten, which keeps file watchers quiet.
 */
export async function writeGenerated(directory, files, inputs) {
  await mkdir(directory, {recursive:true});
  await rm(join(directory, inputsRecordName), {force:true});
  // A writer interrupted before its cleanup leaves its staging directory;
  // one untouched for an hour has no live writer.
  const stagingPrefix = `${basename(directory)}.staging-`;
  for (const name of await readdir(dirname(directory))) {
    if (!name.startsWith(stagingPrefix)) continue;
    const entry = await stat(join(dirname(directory), name)).catch(() => null);
    if (entry && Date.now() - entry.mtimeMs > 60 * 60 * 1000) await rm(join(dirname(directory), name), {recursive:true, force:true});
  }
  const staging = await mkdtemp(join(dirname(directory), stagingPrefix));
  try {
    const replace = async (name, content) => {
      const path = join(directory, name);
      if (await readFile(path, 'utf8').catch(() => null) === content) return;
      await writeFile(join(staging, name), content);
      await renameInto(join(staging, name), path);
    };
    for (const [name, content] of Object.entries(files)) await replace(name, content);
    for (const name of await readdir(directory)) {
      if (!Object.hasOwn(files, name)) await rm(join(directory, name), {recursive:true, force:true});
    }
    const outputs = Object.fromEntries(Object.entries(files).map(([name, content]) => [name, sha256(content)]));
    await replace(inputsRecordName, `${JSON.stringify({format:inputsRecordFormat, inputs, outputs}, null, 2)}\n`);
  } finally {
    await rm(staging, {recursive:true, force:true});
  }
}

/**
 * Run the pumas-rpc contract exporter and return its standard output. The
 * `contract-export` profile keeps this inference-free build out of
 * target/debug, where it would replace the development backend.
 */
function exportFromBackend(flag) {
  process.stderr.write(`desktop contract: running the pumas-rpc exporter (${flag}); the first run compiles it\n`);
  const exported = spawnSync('cargo', ['run','--locked','--profile','contract-export','-p','pumas-rpc','--no-default-features','--features','export-contract','--',flag], {
    cwd:resolve(root,'rust'), encoding:'utf8', maxBuffer:32*1024*1024, stdio:['ignore','pipe','inherit'],
  });
  if (exported.error?.code === 'ENOENT') throw new Error('Generating the desktop contract requires cargo (see rust-toolchain.toml).');
  if (exported.error) throw exported.error;
  if (exported.status !== 0) throw new Error(`The pumas-rpc ${flag} run failed with exit status ${exported.status}.`);
  return exported.stdout;
}

/** The backend export merged with the Electron-owned declarations. */
export async function loadContract(raw) {
  return mergeOwnedContracts(JSON.parse(raw ?? exportFromBackend('--export-desktop-contract')), await electronOwnedContracts());
}

/**
 * Generate unless the directory already holds the output of the current
 * inputs. Inputs are fingerprinted before and after the export, so an edit
 * made while it runs leaves the result unrecorded rather than wrongly current.
 * With `requireCurrent`, a directory that is not current is an error.
 */
export async function ensureGenerated({repository = root, directory = generatedDirectory, load = () => loadContract(), requireCurrent = false} = {}) {
  const before = inputFingerprint(repository);
  if (await isCurrent(directory, before)) return 'current';
  if (requireCurrent) throw new Error(`${directory} is not the contract generated for this checkout, and ${requireCurrentVariable} forbids exporting it again here.`);
  const files = await generate(await load());
  await writeGenerated(directory, files, before === inputFingerprint(repository) ? before : null);
  return 'generated';
}

/**
 * Generation must not depend on where dependencies are installed or where the
 * repository is checked out: CI generates once on Linux and every platform's
 * desktop build ships those bytes. Generate the real contract twice, once
 * through a relocated dependency workspace, and require identical output with
 * no host path in it. When the generated directory is current for this
 * checkout, its bytes must equal the fresh generation; with `requireCurrent`
 * it must be current.
 */
export async function checkDeterministic(contract, {repository = root, directory = generatedDirectory, requireCurrent = false} = {}) {
  const expected = await generate(contract);
  const workspace = await mkdtemp(join(tmpdir(), 'pumas-contract-check-'));
  try {
    await mkdir(join(workspace, 'node_modules'));
    await symlink(fileURLToPath(new URL('../node_modules/ajv', import.meta.url)), join(workspace, 'node_modules/ajv'), 'junction');
    const relocated = await generate(contract, {runtimeRoot:workspace});
    for (const [name, text] of Object.entries(expected)) {
      if (relocated[name] !== text) throw new Error(`Generated ${name} depends on the dependency install location.`);
      for (const hostPath of [repository.replace(/[\\/]+$/, ''), workspace, 'node_modules/']) {
        if (text.includes(hostPath)) throw new Error(`Generated ${name} contains the host path ${JSON.stringify(hostPath)}.`);
      }
    }
  } finally {
    await rm(workspace, {recursive:true, force:true});
  }
  if (await isCurrent(directory, inputFingerprint(repository))) {
    for (const [name, text] of Object.entries(expected)) {
      if (await readFile(join(directory, name), 'utf8') !== text) throw new Error(`${join(directory, name)} claims to be current but differs from a fresh generation.`);
    }
  } else if (requireCurrent) {
    throw new Error(`${directory} is not the contract generated for this checkout.`);
  }
}

/** CI sets CI to a non-empty value; "false" and "0" mean it is not CI. */
function underCi() {
  const value = (process.env.CI ?? '').trim().toLowerCase();
  return value !== '' && value !== 'false' && value !== '0';
}

async function main() {
  const args = process.argv.slice(2);
  const requireCurrent = process.env[requireCurrentVariable] === '1';
  const fixtureIndex = args.indexOf('--fixtures');
  if (fixtureIndex !== -1) {
    const output = args[fixtureIndex + 1];
    if (!output) throw new Error('Missing fixture output path');
    const exported = exportFromBackend('--export-desktop-fixtures');
    JSON.parse(exported);
    await writeFile(output, exported, {flag:'wx', mode:0o600});
    return;
  }
  const schemaIndex = args.indexOf('--schema');
  const schema = schemaIndex === -1 ? undefined : await readFile(args[schemaIndex + 1], 'utf8');
  if (args.includes('--check')) {
    await checkDeterministic(await loadContract(schema), {requireCurrent});
    process.stderr.write('desktop contract: generation is deterministic and free of host paths\n');
    return;
  }
  if (schema !== undefined) {
    // A supplied export is not tied to this checkout, so nothing is recorded as current.
    await writeGenerated(generatedDirectory, await generate(await loadContract(schema)), null);
    return;
  }
  if (args.includes('--ensure')) {
    // Install-time generation is a local convenience. CI generates in the job
    // that owns it and hands the files to later jobs as an artifact.
    if (args.includes('--skip-under-ci') && underCi()) {
      process.stderr.write('desktop contract: not generated at install under CI; the build job generates it\n');
      return;
    }
    const state = await ensureGenerated({requireCurrent});
    process.stderr.write(`desktop contract: ${state === 'current' ? 'already current for this checkout' : `generated in ${generatedDirectory}`}\n`);
    return;
  }
  const before = inputFingerprint();
  const files = await generate(await loadContract());
  await writeGenerated(generatedDirectory, files, before === inputFingerprint() ? before : null);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
