# Plugin Manifests

Each `<id>.json` here is the manifest of one plugin Pumas ships: Ollama,
llama.cpp, ONNX Runtime, Torch, trellis.cpp, Strata and Basalt. A manifest is
the single authority for its plugin's identity, release sources, storage
names, platforms, worker modes, serving adapter, model formats, placement and
presentation ([ADR 0014](../../docs/adr/0014-inference-backend-plugin-system.md),
section 1).

## How they are used

- `pumas-rpc` compiles these files into the build
  (`rust/crates/pumas-rpc/src/plugins/`) and builds the plugin registry from
  them at startup. `basalt.json` is compiled in only where Basalt is
  distributed (the `basalt` feature on Linux x86_64).
- The registry, schema and decoder live in `pumas-core`
  (`rust/crates/pumas-core/src/plugins/`). The library-only build carries no
  manifests.
- A launcher root's `launcher-data/plugins/` copy is not read. Editing a file
  there changes nothing.

## Schema

- `manifestVersion` is required; this Pumas reads version `1`. `kind`
  defaults to `inference_backend`, the only kind so far. Another kind adds its
  own sections without changing how inference backends decode.
- Unknown fields are rejected at every level, and cross-field rules are
  checked: every endpoint belongs to a declared task, controls name declared
  modes, `planned` and `out_of_scope` variants give a reason, `qualified`
  variants name their evidence record, macOS variants are Apple Silicon only,
  and ids, modes and aliases are unique across plugins.
- Evidence records are committed in `evidence/<id>.json`. The variants
  qualified before manifests cite `legacy-platform-qualification`, the
  platform table copied from `process_owner.rs`.
- `legacy` holds the deprecated `get_plugins` fields verbatim. Nothing reads
  them for behavior, except that `check_plugin_health` probes
  `legacy.connection.healthEndpoint` and `call_plugin_endpoint` takes its
  endpoint names and request templates from `legacy.api`. Those paths must
  start with `/`, and the methods are `GET` or `POST`.
- `presentation.engineImage` names an image the frontend ships in
  `frontend/public/`; without one the calm shell draws a monogram.
  `presentation.engineImageDark` optionally names a second shipped image the
  shell shows on the dark theme instead, for a mark whose colours suit only a
  light background. It needs an `engineImage`.

## Changing a manifest

A manifest is reviewed like code. The agent review of a pull request that
touches a manifest or a worker program checks its download sources, its
checksums or digests, and its launch commands (ADR 0014, section 9).

The registry test (`cargo test -p pumas-rpc --bin pumas-rpc plugins::`)
decodes every file here strictly and checks that what the registry projects
is what Pumas served before manifests. CI fails on any violation; at run time
a defect disables only that plugin, with its reason.

A new plugin still needs the code its adapter tier requires (ADR 0014,
section 4); a manifest alone does not make a runtime work.
