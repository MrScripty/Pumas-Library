#!/usr/bin/env python3
"""Collect exact package license texts; fail rather than invent missing terms.

Release builds run this from the locked dependency inputs. The output is build
output (never committed): it is embedded in every artifact and attached to the
release. Generation fails when any dependency has missing or unreadable legal
text, an undeclared or unparseable license, or a license outside the policy.

Only what Pumas redistributes is collected: the Rust crates compiled into
pumas-rpc, the JavaScript bundled into the desktop app, and Electron. Runtimes,
interpreters, wheels and models that Pumas downloads from their upstream on
request (managed CPython and uv, Torch, llama.cpp, ONNX Runtime and others) are
not redistributed by Pumas, so their licenses are not reproduced here.
"""

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[2]
LICENSES = ROOT / "scripts/release/licenses"
RELEASE_VERSION = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["version"]
# rust/deny.toml owns the accepted license list; adding a license there is the
# licensing decision for every collected dependency.
LICENSE_POLICY = "rust/deny.toml"
_LOCATION_SPEC = importlib.util.spec_from_file_location(
    "release_attribution", Path(__file__).with_name("release_attribution.py")
)
LOCATION = importlib.util.module_from_spec(_LOCATION_SPEC)
_LOCATION_SPEC.loader.exec_module(LOCATION)
# Ignored by Git; packaging and metadata steps read the same location.
OUTPUT = LOCATION.directory(ROOT, "default")


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, encoding="utf-8")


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

    Accepts the legacy Cargo "A/B" form as OR. Returns False for an expression
    it cannot parse, so an unknown form fails instead of passing.
    """
    if not isinstance(expression, str) or not expression.strip():
        return False
    text = re.sub(r"\s*/\s*", " OR ", expression.strip())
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
        declared = record["license_declared"]
        if not isinstance(declared, str) or not declared.strip():
            problems.append(f"{identity}: no declared license")
        elif not license_satisfied(declared, allowed):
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
            # Prefixed names such as yaml-rust2's MIT-LICENSE and Apache-LICENSE.
            or re.match(r"(?i)^[a-z0-9.]+[-_]licen[cs]e(\.(txt|md))?$", p.name)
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
    revision = json.loads((root / ".cargo_vcs_info.json").read_text(encoding="utf-8"))["git"][
        "sha1"
    ]
    provenance = next(source for source in sources if source["file"] == "turbojpeg-sys-LICENSE")
    expected = f"https://raw.githubusercontent.com/honzasp/rust-turbojpeg/{revision}/LICENSE"
    if provenance["source"] != expected:
        raise ValueError("Upstream license revision changed: turbojpeg-sys")
    return LICENSES / "turbojpeg-sys-LICENSE"


# Third-party marks the desktop ships, each with its notice beside it.
PUBLIC = ROOT / "frontend/public"
_IMAGE_DIGEST = re.compile(r"^\s+(\S+)\s+sha256 ([0-9a-f]{64})$", re.MULTILINE)


def shipped_image_notices(public):
    """Each `*.LICENSE.txt` beside the desktop's shipped images, in name order.

    A notice names the images it covers with their SHA-256; refuse a notice
    that names none, or whose image is missing or differs from the bytes
    shipped, so the attribution always matches the file it describes.
    """
    found = []
    for notice in sorted(Path(public).glob("*.LICENSE.txt")):
        text = notice.read_text(encoding="utf-8")
        images = _IMAGE_DIGEST.findall(text)
        if not images:
            raise ValueError(f"{notice.name} records no image digest")
        for name, expected in images:
            image = Path(public) / name
            if not image.is_file():
                raise ValueError(f"{notice.name} names {name}, which is not shipped")
            if digest(image.read_bytes()) != expected:
                raise ValueError(f"{name} differs from the digest {notice.name} records")
        found.append((notice, [Path(public) / name for name, _ in images], text))
    return found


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
    sources = json.loads((LICENSES / "sources.json").read_text(encoding="utf-8"))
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
            "objc2-core-foundation",
            "objc2-core-services",
            "objc2-encode",
            "base64-simd",
            "vsimd",
        ):
            revision = json.loads((root / ".cargo_vcs_info.json").read_text(encoding="utf-8"))[
                "git"
            ]["sha1"]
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
    image_inputs = []
    for notice, images, text in shipped_image_notices(PUBLIC):
        names = ", ".join(image.name for image in images)
        sections.append(f"Shipped image: {names}\nNotice: frontend/public/{notice.name}\n\n{text}")
        image_inputs += [notice, *images]
    sqlite = next(p for p in metadata["packages"] if p["name"] == "libsqlite3-sys")
    sqlite_source = Path(sqlite["manifest_path"]).parent / "sqlite3/sqlite3.c"
    blessing = sqlite_source.read_text(encoding="utf-8").split("*/", 1)[0] + "*/"
    sections.append(
        "SQLite bundled by libsqlite3-sys 0.30.1\nSource: https://www.sqlite.org/\n" + blessing
    )
    electron = ROOT / "electron/node_modules/electron"
    version = json.loads((electron / "package.json").read_text(encoding="utf-8"))["version"]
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
No Pumas package bundles an inference runtime or interpreter. Pumas downloads
ONNX Runtime, llama.cpp, Torch, managed CPython (through uv) and models from their
upstream sources on request; those are not redistributed by Pumas and carry their
own licenses from their publishers.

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
                    *(path.relative_to(ROOT).as_posix() for path in image_inputs),
                }
            )
        },
        "notices_sha256": digest(text.encode("utf-8")),
    }
    (OUTPUT / LOCATION.INVENTORY).write_text(
        json.dumps(inventory, indent=2) + "\n", encoding="utf-8"
    )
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
