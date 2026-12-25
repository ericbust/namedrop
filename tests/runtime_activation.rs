#[path = "support/binary.rs"]
mod binary;

#[test]
#[cfg_attr(windows, ignore = "the Unix updater requires Python fcntl")]
fn herdr_update_counts_registered_app_sessions() {
    let out = binary::command("python3")
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/update_hc_gate.py"
        ))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn herdr_runtime_activation_contracts() {
    let out = binary::command("python3")
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/runtime_activation.py"
        ))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
