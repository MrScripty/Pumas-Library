# Issues: Calm GUI

| ID | Severity | Evidence | Disposition | Owner / trigger | State |
| --- | --- | --- | --- | --- | --- |
| CG-I1 | medium | Live run: every llama.cpp release the backend lists is marked `prerelease`, so the version installer (unchanged by this plan) offers none; the engine was installed through `install_version` RPC instead | Defer: pre-existing release-listing behavior, not presentation | Runtime installations plan; trigger: llama.cpp installable from the GUI | `open` |
| CG-I2 | medium | Live run: after a preset was started by the run panel, the shell's runtime-profile snapshot still said Stopped while the presets section said running (FE-I52) | Mitigated: a loaded model marks its engine running and Stop stops the presets serving loaded models; the snapshot staleness itself stays FE-I52 | Frontend remediation FE-I52 | `open` |
| CG-I3 | low | Run options are re-read when the set of loaded models changes, not on every telemetry sample, so the fit can trail other programs' memory use | Accept for now; the verdict says what it estimates | Calm GUI; trigger: a backend run-options update feed | `open` |
| CG-I4 | medium | Live run: llama.cpp reports no `memory_bytes`, so the band shows no per-model segment for it (G4) | Defer to the serving providers | Serving providers; trigger: per-model VRAM/RAM measurement | `open` |
| CG-I5 | low | Find models keeps the previous result-row presentation (`RemoteModelsList`) inside the calm page frame | Next slice M6 | Calm GUI | `open` |
| CG-I6 | low | Refusal text comes from serving validation ("Selected provider does not support this model artifact format") | Accept; a later backend wording pass can name the format | Serving | `open` |
| CG-I7 | low | Live verification used an isolated launcher root with llama.cpp only; Ollama, ONNX Runtime and Torch were exercised in their not-installed state | Record; owner verification on the real library covers the rest | Owner | `closed` (owner reviewed the real library, 2026-12-18) |
