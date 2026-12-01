# 0.8.0 S3 attribution

This profile selects `pumas-rpc` with default inference features plus `s3`, for
Linux x86_64, macOS arm64 and Windows x86_64. It includes the locked Rust
normal/build closure, production JavaScript closure and checked native-runtime
notice supersets. Since `s3` became a default `pumas-rpc` feature (after 0.8.0), the default inventory
also covers the S3 closure; this profile remains the binding for S3 provenance builds.

Generate with `python3 scripts/release/generate-notices.py --features s3` and
validate with `node scripts/release/check-attribution.cjs --features s3`.
Inference headless candidates bind this profile's inventory and notice bytes.
The inventory does not certify runtime bundling, native execution, model quality,
signing or release acceptance. Candidate version preparation creates no release.
