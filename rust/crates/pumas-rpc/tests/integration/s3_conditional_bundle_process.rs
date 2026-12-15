//! Actual production process with authored HTTPS packages; no provider/inference.
#![cfg(all(
    feature = "s3",
    not(feature = "inference-plugins"),
    target_os = "linux"
))]
#[test]
fn conditional_authored_bundles_use_existing_rpc_owners() {
    let output = std::process::Command::new("python3")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../scripts/tests/qualify-s3-authored-conditional-rpc.py"),
        )
        .arg("--rpc")
        .arg(crate::rpc_binary())
        // Passed on to the backend: a product build refuses to start.
        .env(crate::REQUIRE_TEST_BUILD, "1")
        .output()
        .expect("owned process qualification must launch");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8_lossy(&output.stdout));
}
