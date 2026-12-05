#[path = "support/binary.rs"]
mod binary;

#[test]
fn host_kind_branches_are_exhaustive() {
    let output = binary::command("python3")
        .args(["-B", "-I", "-c", "import runpy, sys; sys.path.insert(0, 'tests'); runpy.run_path('tests/mux_kind_guard.py', run_name='__main__'); runpy.run_path('tests/mux_kind_guard_regression.py', run_name='__main__')"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run the host-kind source guard");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn compiler_rejects_host_equality_and_membership() {
    let build = toolchain_command(env!("CARGO"))
        .args(["build", "--locked", "--lib", "--message-format=json"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("build the exact library for compiler probes");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let library = String::from_utf8_lossy(&build.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| {
            event["reason"] == "compiler-artifact" && event["target"]["name"] == "namedrop"
        })
        .flat_map(|event| event["filenames"].as_array().cloned().unwrap_or_default())
        .filter_map(|filename| filename.as_str().map(std::path::PathBuf::from))
        .find(|filename| {
            filename
                .extension()
                .is_some_and(|extension| extension == "rlib")
        })
        .expect("Cargo's exact namedrop rlib artifact");
    let dependencies = library.parent().unwrap().join("deps");
    let rustc = std::env::var_os("RUSTC")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO"))
                .with_file_name(format!("rustc{}", std::env::consts::EXE_SUFFIX))
        });
    let scratch = std::env::temp_dir().join(format!("namedrop-kind-guard-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let fixtures = [
        (
            "baseline",
            "let kind = MuxKind::Rex; let _ = match kind { MuxKind::Herdr => 1, MuxKind::Rex => 2, MuxKind::Hc => 3 };",
            true,
        ),
        (
            "qualified",
            "let kind = MuxKind::Rex; let _ = kind == MuxKind::Rex;",
            false,
        ),
        (
            "glob",
            "use MuxKind::*; let kind = Rex; let _ = kind == Rex;",
            false,
        ),
        (
            "alias",
            "use MuxKind as K; let kind = K::Rex; let _ = kind == K::Rex;",
            false,
        ),
        (
            "reference",
            "let kind = &MuxKind::Rex; let _ = kind == &MuxKind::Rex;",
            false,
        ),
        (
            "option",
            "let kind = Some(MuxKind::Rex); let _ = kind == Some(MuxKind::Rex);",
            false,
        ),
        (
            "method",
            "let kind = MuxKind::Rex; let _ = kind.eq(&MuxKind::Rex);",
            false,
        ),
        (
            "membership",
            "let kind = MuxKind::Rex; let _ = [MuxKind::Rex].contains(&kind);",
            false,
        ),
        (
            "self",
            "trait Probe { fn check(self) -> bool; } impl Probe for MuxKind { fn check(self) -> bool { self == Self::Rex } }",
            false,
        ),
    ];
    for (name, body, accepted) in fixtures {
        let source = scratch.join(format!("{name}.rs"));
        std::fs::write(
            &source,
            format!("use namedrop::mux::MuxKind; fn main() {{ {body} }}"),
        )
        .unwrap();
        let output = toolchain_command(&rustc)
            .args(["--edition=2024", "--emit=metadata", "--extern"])
            .arg(format!("namedrop={}", library.display()))
            .arg("-L")
            .arg(format!("dependency={}", dependencies.display()))
            .arg("--out-dir")
            .arg(&scratch)
            .arg(&source)
            .output()
            .expect("run compiler host-dispatch probe");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), accepted, "{name}: {errors}");
        if !accepted {
            assert!(
                ["E0369", "E0277", "E0599"]
                    .iter()
                    .any(|code| errors.contains(code)),
                "{name} failed for an unrelated reason: {errors}"
            );
        }
    }
    std::fs::remove_dir_all(scratch).unwrap();
}

fn toolchain_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("original HOME"));
    let mut command = binary::command(program);
    for (variable, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        command.env(
            variable,
            std::env::var_os(variable).unwrap_or_else(|| home.join(directory).into()),
        );
    }
    command
}

#[test]
fn compiler_commands_pin_toolchain_homes() {
    let command = toolchain_command(env!("CARGO"));
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("original HOME"));
    for (variable, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        let expected = std::env::var_os(variable).unwrap_or_else(|| home.join(directory).into());
        let actual = command.get_envs().find(|(name, _)| *name == variable);
        assert_eq!(
            actual.and_then(|(_, value)| value),
            Some(expected.as_os_str()),
            "compiler commands must explicitly preserve {variable} before HOME isolation"
        );
    }
}
