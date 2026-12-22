#[path = "support/binary.rs"]
mod binary;

#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn update_preflight_skips_unrelated_repository_contents() {
    let output = crate::binary::command("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/update_preflight.py"
        ))
        .output()
        .expect("Python 3 is required for the update preflight check");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn guided_update_fake_host_lifecycle() {
    let output = crate::binary::command("python3")
        .env("NAMEDROP_TEST_BINARY", crate::binary::namedrop_path())
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/update_lifecycle.py"
        ))
        .output()
        .expect("Python 3 is required for the guided update lifecycle check");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
