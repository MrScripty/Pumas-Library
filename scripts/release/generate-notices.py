#!/usr/bin/env python3
"""Collect exact package license texts; fail rather than invent missing terms.

Release builds run this from the locked dependency inputs. The output is build
output (never committed): it is embedded in every artifact and attached to the
release. Generation fails when any dependency has missing or unreadable legal
text, an undeclared or unparseable license, or a license outside the policy.
"""

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tomllib
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[2]
LICENSES = ROOT / "scripts/release/licenses"
RELEASE_VERSION = json.loads((ROOT / "package.json").read_text())["version"]
# rust/deny.toml owns the accepted license list; adding a license there is the
# licensing decision for every collected dependency.
LICENSE_POLICY = "rust/deny.toml"
# The managed CPython distribution (downloaded by Pumas, never bundled) carries
# the PSF and CNRI Python licenses, accepted for that distribution only.
MANAGED_PYTHON_LICENSES = frozenset({"Python-2.0", "CNRI-Python"})
MANAGED_PYTHON_SCOPE = "Managed Python full-archive notice superset"
MANAGED_PYTHON_CATALOG = "scripts/release/licenses/managed-python-sources.json"
ARTIFACT_PLAN = "scripts/release/artifact-plan.json"
MANAGED_PYTHON_PINS = "rust/crates/pumas-app-manager/src/version_manager/managed_python.rs"
PBS_MAPPING = "scripts/release/torch-managed-python-acceptance.py"
_SUPPLEMENTAL_SPEC = importlib.util.spec_from_file_location(
    "managed_python_supplemental", Path(__file__).with_name("managed_python_supplemental.py")
)
SUPPLEMENTAL = importlib.util.module_from_spec(_SUPPLEMENTAL_SPEC)
_SUPPLEMENTAL_SPEC.loader.exec_module(SUPPLEMENTAL)
_LOCATION_SPEC = importlib.util.spec_from_file_location(
    "release_attribution", Path(__file__).with_name("release_attribution.py")
)
LOCATION = importlib.util.module_from_spec(_LOCATION_SPEC)
_LOCATION_SPEC.loader.exec_module(LOCATION)
# Ignored by Git; packaging and metadata steps read the same location.
OUTPUT = LOCATION.directory(ROOT, "default")
UV_ARM_TARGETS = {
    "LinuxX8664": "x86_64-unknown-linux-gnu",
    "WindowsX8664": "x86_64-pc-windows-msvc",
    "MacosArm64": "aarch64-apple-darwin",
}


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def allowed_licenses(policy_path):
    with policy_path.open("rb") as stream:
        allow = tomllib.load(stream).get("licenses", {}).get("allow")
    if not isinstance(allow, list) or not allow or not all(isinstance(item, str) for item in allow):
        raise ValueError(f"No [licenses].allow list in {policy_path.name}")
    return frozenset(allow)


def license_satisfied(expression, allowed):
    """Evaluate a declared SPDX expression against the allowed identifiers.

    Accepts the legacy Cargo "A/B" form as OR and a comma-separated list
    (PYTHON.json `licenses`) as AND. Returns False for an expression it cannot
    parse, so an unknown form fails instead of passing.
    """
    if not isinstance(expression, str) or not expression.strip():
        return False
    text = re.sub(r"\s*/\s*", " OR ", expression.strip())
    text = re.sub(r"\s*,\s*", " AND ", text)
    tokens = re.findall(r"\(|\)|[A-Za-z0-9.+-]+|\S", text)
    position = 0
    identifier = re.compile(r"[A-Za-z0-9.+-]+")
    keywords = {"AND", "OR", "WITH"}

    def peek():
        return tokens[position] if position < len(tokens) else None

    def take(expected=None):
        nonlocal position
        token = peek()
        if token is None or (expected is not None and token != expected):
            raise ValueError
        position += 1
        return token

    def name():
        token = take()
        if token in keywords or not identifier.fullmatch(token):
            raise ValueError
        return token

    def leaf():
        if peek() == "(":
            take("(")
            value = either()
            take(")")
            return value
        token = name()
        if peek() == "WITH":
            take("WITH")
            token = f"{token} WITH {name()}"
        return token in allowed

    def both():
        values = [leaf()]
        while peek() == "AND":
            take("AND")
            values.append(leaf())
        return all(values)

    def either():
        values = [both()]
        while peek() == "OR":
            take("OR")
            values.append(both())
        return any(values)

    try:
        result = either()
    except ValueError:
        return False
    return result if position == len(tokens) else False


def policy_violations(records, texts, allowed):
    """List every record whose license or legal text the release cannot ship."""
    problems = []
    for record in records:
        identity = f"{record['name']}@{record['version']}"
        permitted = (
            allowed | MANAGED_PYTHON_LICENSES
            if record["scope"].startswith(MANAGED_PYTHON_SCOPE)
            else allowed
        )
        declared = record["license_declared"]
        if not isinstance(declared, str) or not declared.strip():
            problems.append(f"{identity}: no declared license")
        elif not license_satisfied(declared, permitted):
            problems.append(f"{identity}: license '{declared}' is not allowed by {LICENSE_POLICY}")
        if not record["texts"]:
            problems.append(f"{identity}: no license text")
    problems.extend(texts)
    return problems


def license_files(root):
    return sorted(
        p
        for p in root.rglob("*")
        if p.is_file()
        and (
            re.match(r"(?i)^(licen[cs]e|copying|copyright|notice|unlicense)([._-].*)?$", p.name)
            or p.parent.name == "LICENSES"
        )
    )


def rust_license_files(package, root):
    files = license_files(root)
    if package == "turbojpeg-sys":
        # The bundled native codec's LICENSE.md incorporates the IJG license
        # from this exact README. It is legal text, not a general README scan.
        for relative in ("libjpeg-turbo/LICENSE.md", "libjpeg-turbo/README.ijg"):
            required = root / relative
            if not required.is_file():
                raise ValueError(f"Missing bundled JPEG legal text: {relative}")
            if required not in files:
                files.append(required)
    return sorted(files)


def jpeg_wrapper_license(root, sources):
    # The sys crate archive omits the repository-level wrapper MIT text.
    # Bind that official text to the exact published crate's VCS revision.
    revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
    provenance = next(source for source in sources if source["file"] == "turbojpeg-sys-LICENSE")
    expected = f"https://raw.githubusercontent.com/honzasp/rust-turbojpeg/{revision}/LICENSE"
    if provenance["source"] != expected:
        raise ValueError("Upstream license revision changed: turbojpeg-sys")
    return LICENSES / "turbojpeg-sys-LICENSE"


def repository_file(name):
    if (
        not isinstance(name, str)
        or not name
        or Path(name).is_absolute()
        or "\\" in name
        or any(part in ("", ".", "..") for part in name.split("/"))
    ):
        raise ValueError(f"Invalid attribution path: {name}")
    path = ROOT / name
    if ".." in Path(name).parts or not path.resolve().is_relative_to(ROOT.resolve()):
        raise ValueError(f"Attribution path escapes repository: {name}")
    return path


def retained_provider_pins(expected_targets):
    source = repository_file(MANAGED_PYTHON_PINS).read_text(encoding="utf-8")
    version = re.findall(r'^const UV_VERSION: &str = "([0-9]+\.[0-9]+\.[0-9]+)";', source, re.M)
    base = re.findall(
        r'^const UV_BASE_URL: &str = "https://releases\.astral\.sh/github/uv/releases/download/([0-9.]+)/";',
        source,
        re.M,
    )
    block = re.search(r"fn pin\(self\) -> UvPin \{(.*?)\n    fn accepts_observed", source, re.S)
    pins = re.findall(
        r'Self::(\w+) => UvPin \{\s*archive: "uv-([a-z0-9_-]+)\.(?:tar\.gz|zip)",\s*sha256: "([0-9a-f]{64})"',
        block.group(1) if block else "",
    )
    if (
        len(version) != 1
        or base != version
        or len(pins) != 3
        or {arm for arm, _, _ in pins} != set(UV_ARM_TARGETS)
        or {target for _, target, _ in pins} != expected_targets
        or any(UV_ARM_TARGETS[arm] != target for arm, target, _ in pins)
    ):
        raise ValueError("Managed uv pins do not match desktop targets")
    return version[0], {target: sha256 for _, target, sha256 in pins}


def retained_full_archive_mapping(expected_targets):
    source = repository_file(PBS_MAPPING).read_text(encoding="utf-8")
    release = re.findall(r'^REVIEWED_PBS_RELEASE = "([0-9]{8})"$', source, re.M)
    block = re.search(r"^FULL_FLAVORS = \{(.*?)^\}", source, re.M | re.S)
    flavors = re.findall(
        r'^    "([a-z0-9_-]+)": "([a-z0-9+]+)",$', block.group(1) if block else "", re.M
    )
    if (
        len(release) != 1
        or len(flavors) != 3
        or {target for target, _ in flavors} != expected_targets
    ):
        raise ValueError("Managed CPython full-archive mapping does not match desktop targets")
    return release[0], dict(flavors)


def collect_managed_python(add):
    plan = json.loads(repository_file(ARTIFACT_PLAN).read_bytes())
    expected_targets = {item["rust_target"] for item in plan["desktop_targets"]}
    uv_version, uv_pins = retained_provider_pins(expected_targets)
    pbs_release, full_flavors = retained_full_archive_mapping(expected_targets)
    catalog = json.loads(repository_file(MANAGED_PYTHON_CATALOG).read_bytes())
    entries = catalog.get("targets")
    if catalog.get("schema_version") != 1 or not isinstance(entries, list):
        raise ValueError("Invalid managed CPython attribution catalog")
    if (
        len(expected_targets) != 3
        or len(entries) != 3
        or {item.get("target") for item in entries} != expected_targets
    ):
        raise ValueError("Managed CPython attribution must cover exactly three native targets")
    inventory, inputs = (
        [],
        {ARTIFACT_PLAN, MANAGED_PYTHON_CATALOG, MANAGED_PYTHON_PINS, PBS_MAPPING},
    )
    supplemental_records = SUPPLEMENTAL.load_records(
        repository_file(SUPPLEMENTAL.DIRECTORY), pbs_release, expected_targets
    )
    for item in sorted(entries, key=lambda item: item["target"]):
        target = item["target"]
        report_name = item["runtime_report"]
        manifest_name = item["manifest"]
        report = json.loads(repository_file(report_name).read_bytes())
        manifest_path = repository_file(manifest_name)
        manifest = json.loads(manifest_path.read_bytes())
        inputs.update((report_name, manifest_name))
        distribution = report["managed_python"]["distribution"]
        provider = report["managed_python"]["provider"]
        version = distribution["version"]
        source_url = distribution["sourceUrl"]
        full_name = f"cpython-{version}+{pbs_release}-{target}-{full_flavors[target]}-full.tar.zst"
        expected_full_url = (
            "https://github.com/astral-sh/python-build-standalone/releases/download/"
            f"{pbs_release}/{quote(full_name, safe='-._~')}"
        )
        expected_selected_urls = {
            "https://releases.astral.sh/github/python-build-standalone/releases/download/"
            f"{pbs_release}/{quote(f'cpython-{version}+{pbs_release}-{target}-{flavor}.tar.gz', safe='-._~')}"
            for flavor in ("install_only", "install_only_stripped")
        }
        if (
            distribution["implementation"] != "CPython"
            or distribution["targetTriple"] != target
            or not re.fullmatch(r"\d+\.\d+\.\d+", version)
            or not distribution["catalogKey"].startswith(f"cpython-{version}-")
            or provider["name"] != "uv"
            or provider["version"] != uv_version
            or provider["archiveSha256"] != uv_pins[target]
            or manifest["target"] != target
            or manifest["source_url"] != source_url
            or source_url not in expected_selected_urls
            or manifest["archive_url"] != expected_full_url
            or manifest["archive_name"] != full_name
            or not re.fullmatch(r"[0-9a-f]{64}", manifest["archive_sha256"])
        ):
            raise ValueError(f"Managed CPython selected/full archive mismatch: {target}")
        full_archive = manifest_path.parent / "full-archive"
        python_ref = manifest["python_json"]
        if python_ref["path"] != "PYTHON.json":
            raise ValueError(f"Invalid managed CPython PYTHON.json path: {target}")
        python_name = (full_archive / "PYTHON.json").relative_to(ROOT).as_posix()
        python_bytes = repository_file(python_name).read_bytes()
        if digest(python_bytes) != python_ref["sha256"] or len(python_bytes) != python_ref["size"]:
            raise ValueError(f"Changed managed CPython PYTHON.json: {target}")
        python = json.loads(python_bytes)
        if (
            python["target_triple"] != target
            or python["python_version"] != version
            or python["build_options"] != full_flavors[target]
        ):
            raise ValueError(f"Managed CPython PYTHON.json identity mismatch: {target}")
        inputs.add(python_name)
        files = manifest["files"]
        if not isinstance(files, list) or not files:
            raise ValueError(f"No managed CPython legal files: {target}")
        names = [entry["path"] for entry in files]
        if len(names) != len(set(names)) or any(
            not re.fullmatch(r"licenses/[A-Za-z0-9._-]+", name) for name in names
        ):
            raise ValueError(f"Invalid managed CPython legal file list: {target}")
        if (
            set(names)
            != {
                path.relative_to(full_archive).as_posix()
                for path in (full_archive / "licenses").iterdir()
                if path.is_file()
            }
            or python["license_path"] not in names
        ):
            raise ValueError(f"Incomplete managed CPython legal file list: {target}")
        legal_files = []
        for entry in sorted(files, key=lambda entry: entry["path"]):
            name = (full_archive / entry["path"]).relative_to(ROOT).as_posix()
            data = repository_file(name).read_bytes()
            if digest(data) != entry["sha256"]:
                raise ValueError(f"Changed managed CPython legal file: {name}")
            legal_files.append({"path": name, "sha256": entry["sha256"]})
            inputs.add(name)
        supplemental = SUPPLEMENTAL.select(
            supplemental_records,
            target,
            SUPPLEMENTAL.declared_license_paths(python),
            set(names),
            strict=True,
        )
        add(
            "CPython full archive",
            version,
            ", ".join(python["licenses"]),
            manifest["archive_url"],
            full_archive,
            [
                full_archive / entry["path"]
                for entry in sorted(files, key=lambda entry: entry["path"])
            ],
            f"Managed Python full-archive notice superset for {target}; selected install-only runtime tracked separately",
        )
        supplemental_files = []
        for record in supplemental:
            text_name = record["text_path"].relative_to(ROOT).as_posix()
            record_name = record["record_path"].relative_to(ROOT).as_posix()
            source = record["source_archive"]
            add(
                record["component"],
                record["version"],
                record["license"],
                source["url"],
                LICENSES,
                [record["text_path"]],
                f"Managed Python supplemental license text for {target}; PYTHON.json declares "
                f"{record['declared_path']} but the CPython full archive omits it; supplied "
                f"from {record['path_in_source_archive']} in the source archive pinned by "
                f"python-build-standalone {record['python_build_standalone_release']} "
                f"(sha256 {source['sha256']}), not from the CPython archive",
            )
            supplemental_files.append(
                {
                    "declared_path": record["declared_path"],
                    "path": text_name,
                    "sha256": record["sha256"],
                    "provenance": record_name,
                }
            )
            inputs.update((text_name, record_name))
        inventory.append(
            {
                "target": target,
                "runtime_report": report_name,
                "manifest": manifest_name,
                "catalog_key": distribution["catalogKey"],
                "selected_install_only_url": source_url,
                "provider_name": provider["name"],
                "provider_version": provider["version"],
                "provider_archive_sha256": provider["archiveSha256"],
                "full_archive_url": manifest["archive_url"],
                "full_archive_sha256": manifest["archive_sha256"],
                "python_json": python_name,
                "legal_files": legal_files,
                "supplemental_legal_files": supplemental_files,
            }
        )
    return inventory, inputs, uv_version


def collect(features=()):
    metadata = json.loads(
        run(
            "cargo",
            "metadata",
            "--locked",
            "--offline",
            "--manifest-path",
            "rust/Cargo.toml",
            "--format-version",
            "1",
            *(["--features", "pumas-rpc/" + features[0]] if features else []),
        )
    )
    feature_args = ["--features", ",".join(features)] if features else []
    targets = ("x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc")
    tree = "\n".join(
        run(
            "cargo",
            "tree",
            "--locked",
            "--offline",
            "--manifest-path",
            "rust/Cargo.toml",
            "-p",
            "pumas-rpc",
            "--target",
            target,
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--format",
            "{p}",
            *feature_args,
        )
        for target in targets
    )
    selected = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    records, sections = [], []
    sources = json.loads((LICENSES / "sources.json").read_text())
    for source in sources:
        if digest((LICENSES / source["file"]).read_bytes()) != source["sha256"]:
            raise ValueError(f"Changed upstream license: {source['file']}")

    text_problems = []

    def add(name, version, license_id, source, root, files, scope):
        record = {
            "name": name,
            "version": version,
            "license_declared": license_id,
            "source": source,
            "scope": scope,
            "texts": [],
        }
        section = [
            f"{name} {version} ({scope})",
            f"Source: {source}",
            f"Declared license: {license_id}",
        ]
        if isinstance(license_id, str) and "MPL-2.0" in license_id:
            section.append(
                "Unmodified covered source is available from the versioned source URL above."
            )
        for file in files:
            data = file.read_bytes()
            label = file.relative_to(root if file.is_relative_to(root) else LICENSES).as_posix()
            try:
                text = data.decode("utf-8")
            except UnicodeDecodeError:
                text_problems.append(f"{name}@{version}: {label} is not UTF-8 text")
                continue
            if not text.strip():
                text_problems.append(f"{name}@{version}: {label} is empty")
                continue
            section.extend([f"--- {label} ---", text])
            record["texts"].append({"path": label, "sha256": digest(data)})
        records.append(record)
        sections.append("\n".join(section))

    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if (package["name"], "v" + package["version"]) not in selected or package["source"] is None:
            continue
        root = Path(package["manifest_path"]).parent
        files = rust_license_files(package["name"], root)
        if package["name"] == "turbojpeg-sys":
            files.append(jpeg_wrapper_license(root, sources))
        if package["name"] in (
            "binrw",
            "binrw_derive",
            "governor",
            "block2",
            "dispatch2",
            "objc2",
            "objc2-encode",
            "base64-simd",
            "vsimd",
        ):
            revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
            name = (
                "binrw-LICENSE"
                if package["name"].startswith("binrw")
                else "simd-LICENSE"
                if package["name"] in ("base64-simd", "vsimd")
                else package["name"] + "-LICENSE"
            )
            provenance = next(source for source in sources if source["file"] == name)
            if revision not in provenance["source"]:
                raise ValueError(f"Upstream license revision changed: {package['name']}")
            root = LICENSES
            files = [root / name]
        add(
            package["name"],
            package["version"],
            package["license"],
            f"https://crates.io/api/v1/crates/{package['name']}/{package['version']}/download",
            root,
            files,
            "Rust normal/build dependency, all desktop targets; conservative superset",
        )

    required_rust = {
        (name, version[1:]) for name, version in selected if not name.startswith("pumas-")
    }
    covered_rust = {(record["name"], record["version"]) for record in records}
    if required_rust != covered_rust:
        raise ValueError(
            f"Incomplete Rust attribution closure: {sorted(required_rust - covered_rust)}"
        )

    # Include the production JS closure, not just tree-shaken renderer modules.
    # Resolve from each package's own directory to follow pnpm's exact graph.
    js = json.loads(
        run(
            "node",
            "--input-type=module",
            "-e",
            """
import {createRequire} from 'node:module';
import fs from 'node:fs'; import path from 'node:path';
const seen=new Map();
function walk(dir) {
 const p=JSON.parse(fs.readFileSync(path.join(dir,'package.json')));
 for(const name of Object.keys(p.dependencies??{})) {
  const req=createRequire(path.join(dir,'package.json'));
  let manifest;
  try { manifest=req.resolve(name+'/package.json'); }
  catch { let d=path.dirname(req.resolve(name)); while(!fs.existsSync(path.join(d,'package.json'))) d=path.dirname(d); manifest=path.join(d,'package.json'); }
  const child=JSON.parse(fs.readFileSync(manifest));
  const key=child.name+'@'+child.version;
  if(seen.has(key))continue;
  const base=fs.realpathSync(path.dirname(manifest));
  seen.set(key,{...child,dir:base}); walk(base);
 }
}
walk(path.resolve('frontend'));walk(path.resolve('electron'));
console.log(JSON.stringify([...seen.values()]));
""",
        )
    )
    for package in sorted(js, key=lambda p: (p["name"], p["version"])):
        root = Path(package["dir"])
        files = [p for p in license_files(root) if "node_modules" not in p.relative_to(root).parts]
        add(
            package["name"],
            package["version"],
            package.get("license"),
            f"https://www.npmjs.com/package/{package['name']}/v/{package['version']}",
            root,
            files,
            "JavaScript production dependency closure; includes tree-shaken code",
        )
    add(
        "ONNX Runtime",
        "1.24.2",
        "MIT",
        "https://github.com/microsoft/onnxruntime/tree/v1.24.2",
        LICENSES,
        [
            LICENSES / "onnxruntime-LICENSE",
            LICENSES / "onnxruntime-ThirdPartyNotices.txt",
            LICENSES / "pyke-ort-artifacts-LICENSE",
        ],
        "Native runtime downloaded by Pumas into its version manager from official "
        "microsoft/onnxruntime releases; not bundled in any Pumas package. Upstream "
        "notice text reviewed at this version",
    )
    managed_python, managed_inputs, uv_version = collect_managed_python(add)
    add(
        "uv",
        uv_version,
        "MIT OR Apache-2.0",
        f"https://github.com/astral-sh/uv/tree/{uv_version}",
        LICENSES,
        [
            LICENSES / f"uv-{uv_version}-LICENSE-MIT",
            LICENSES / f"uv-{uv_version}-LICENSE-APACHE",
        ],
        "Managed Python provider runtime executable downloaded by Pumas; not bundled",
    )
    sqlite = next(p for p in metadata["packages"] if p["name"] == "libsqlite3-sys")
    sqlite_source = Path(sqlite["manifest_path"]).parent / "sqlite3/sqlite3.c"
    blessing = sqlite_source.read_text().split("*/", 1)[0] + "*/"
    sections.append(
        "SQLite bundled by libsqlite3-sys 0.30.1\nSource: https://www.sqlite.org/\n" + blessing
    )
    electron = ROOT / "electron/node_modules/electron"
    version = json.loads((electron / "package.json").read_text())["version"]
    add(
        "Electron",
        version,
        "MIT",
        f"https://github.com/electron/electron/tree/v{version}",
        electron,
        [electron / "LICENSE"],
        "Desktop runtime; bundled Chromium notices remain adjacent to executable",
    )
    problems = policy_violations(records, text_problems, allowed_licenses(ROOT / LICENSE_POLICY))
    if problems:
        raise ValueError(
            "Release attribution cannot be generated:\n  " + "\n  ".join(sorted(problems))
        )
    OUTPUT.mkdir(parents=True, exist_ok=True)
    header = f"""Pumas Library {RELEASE_VERSION} — Third-party notices

Texts below are reproduced from the resolved packages or pinned upstream sources.
Rust normal/build dependencies across desktop targets and the JavaScript production
closure are conservative supersets, not assertions that all listed code is linked.
Electron also supplies LICENSE.electron.txt and LICENSES.chromium.html beside the
application executable. Those files are part of this attribution and must be retained.
ONNX upstream notices are included in full. No Pumas package bundles an inference
runtime: Pumas downloads ONNX Runtime, llama.cpp and Torch into its version manager
on request. The ONNX Runtime and uv notices cover runtimes downloaded by Pumas,
not bundled binaries.
Managed CPython full-archive notices are target-scoped supersets for separately
selected install-only distributions; each archive identity is recorded below.
Where a CPython PYTHON.json declares a license file that its full archive omits,
a separately labelled supplemental notice reproduces that component's license
file from the source archive pinned by python-build-standalone; it is not an
archive member.

"""
    text = header + ("\n\n" + "=" * 78 + "\n\n").join(sections) + "\n"
    (OUTPUT / LOCATION.NOTICES).write_bytes(text.encode("utf-8"))
    inventory = {
        "schema_version": 1,
        "release_version": RELEASE_VERSION,
        "rust_profile": {
            "package": "pumas-rpc",
            "default_features": True,
            "features": list(features),
            "targets": list(targets),
        },
        "rust_dependencies": [
            {"name": name, "version": version[1:]}
            for name, version in sorted(selected)
            if not name.startswith("pumas-")
        ],
        "packages": records,
        "sources": sources,
        "managed_python": managed_python,
        "input_sha256": {
            p: digest((ROOT / p).read_bytes())
            for p in sorted(
                {
                    "rust/Cargo.lock",
                    "rust/Cargo.toml",
                    "rust/crates/pumas-core/Cargo.toml",
                    "rust/crates/pumas-rpc/Cargo.toml",
                    "rust/crates/pumas-app-manager/Cargo.toml",
                    "pnpm-lock.yaml",
                    "electron/package.json",
                    "frontend/package.json",
                    LICENSE_POLICY,
                    *managed_inputs,
                }
            )
        },
        "notices_sha256": digest(text.encode()),
    }
    (OUTPUT / LOCATION.INVENTORY).write_text(json.dumps(inventory, indent=2) + "\n")
    print(f"Collected {len(records)} package notice entries into {OUTPUT}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--features", choices=("s3",), help="Include the optional S3 release closure"
    )
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.output:
        OUTPUT = args.output.resolve()
    elif args.features:
        OUTPUT = LOCATION.directory(ROOT, args.features)
    collect((args.features,) if args.features else ())
