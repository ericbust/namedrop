//! `scripts/run.py`, the launcher Herdr's Windows entries start.
#![cfg(windows)]

#[path = "support/binary.rs"]
mod binary;
#[path = "support/executable.rs"]
mod executable;

use std::{fs, path::PathBuf, process::Output};

/// A checkout holding `scripts/run.py` and, when `namedrop` is given, a
/// `bin\namedrop.exe` that runs that Python script.
struct Checkout(PathBuf);

impl Checkout {
    fn new(name: &str, namedrop: Option<&str>) -> Self {
        let root = std::env::temp_dir().join(format!(
            "namedrop-windows-launcher-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/run.py"),
            root.join("scripts/run.py"),
        )
        .unwrap();
        if let Some(script) = namedrop {
            fs::create_dir_all(root.join("bin")).unwrap();
            executable::write_executable(root.join("bin/namedrop"), script);
        }
        Self(root)
    }

    fn run(&self, pane: Option<&str>, arguments: &[&str]) -> Output {
        let mut command = binary::command("python");
        command
            .arg(self.0.join("scripts/run.py"))
            .args(arguments)
            .env_remove("HERDR_PANE_ID");
        if let Some(pane) = pane {
            command.env("HERDR_PANE_ID", pane);
        }
        command.output().unwrap()
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ECHO: &str =
    "#!/usr/bin/env python3\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\nsys.exit(7)\n";

/// Herdr's pane goes first, as `run.sh` passes it, and Namedrop's arguments and
/// exit status pass through unchanged, a JSON argument among them.
#[test]
fn run_passes_herdr_s_pane_the_arguments_and_the_exit_status() {
    let checkout = Checkout::new("pass", Some(ECHO));
    let output = checkout.run(
        Some("p1"),
        &["activate", "--input-json", r#"{"confirmed":true}"#],
    );
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let arguments: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        arguments,
        [
            "--herdr-pane",
            "p1",
            "activate",
            "--input-json",
            r#"{"confirmed":true}"#
        ]
    );

    let output = checkout.run(None, &["doctor"]);
    let arguments: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(arguments, ["doctor"]);
}

#[test]
fn run_without_a_build_says_how_to_build_one() {
    let checkout = Checkout::new("missing", None);
    let output = checkout.run(Some("p1"), &["doctor"]);
    assert_eq!(output.status.code(), Some(69), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(r"bin\namedrop.exe is missing"), "{error}");
    assert!(error.contains(r"python scripts\build.py"), "{error}");
}
