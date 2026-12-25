//! Publishes the executables a test then runs.
//!
//! A test binary runs its tests on threads, and many of them spawn processes.
//! A spawned child holds a copy of every descriptor its parent has open until
//! it execs, close-on-exec ones included. While that copy of a write
//! descriptor exists, the kernel refuses to run the file (ETXTBSY), so a test
//! that writes a script and runs it can fail because another test spawned
//! something in between. Here the file is opened for writing only in a child
//! process, where no spawn of this process can copy the descriptor, and the
//! child has exited before the file is run.
//!
//! The child fills a new file beside the path and renames it into place, so a
//! path whose previous executable is still running can be replaced too.
//!
//! Windows refuses no run for an open write handle, so there this process
//! writes the file itself. Windows runs no script by its `#!` line either: a
//! script published at `path` gets a small shim at `path.exe`, which Windows
//! runs for `path` and finds on `PATH`. The shim runs the script with Git's
//! `sh`, or with Python when its `#!` line names Python, so the scripts tests
//! write for Unix serve as the programs Namedrop runs on Windows too.

#![allow(dead_code)]

use std::path::Path;
#[cfg(unix)]
use std::{
    io::Write,
    process::{Child, Command, Stdio},
};

/// Publishes an executable that writes exact UTF-8 `text` to stdout with no
/// trailing newline and exits with status 0.
pub fn write_stdout_executable(path: impl AsRef<Path>, text: &str) {
    #[cfg(unix)]
    write_executable(
        path,
        format!(
            "#!/bin/sh\nprintf '%s' '{}'\n",
            text.replace('\'', "'\"'\"'")
        ),
    );
    #[cfg(windows)]
    write_executable(
        path,
        format!(
            "#!/usr/bin/env python3\nimport sys\nsys.stdout.buffer.write({:?}.encode('utf-8'))\n",
            text
        ),
    );
}

/// Publishes `contents` at `path` as an executable: a Windows program as
/// itself, and anything else as a script with a shim beside it. A script
/// runs the `python` on `PATH` where it names a Unix one, since Windows has
/// no `/usr/bin/python3` and its `python3` may be only a Store alias.
#[cfg(windows)]
pub fn write_executable(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    let path = path.as_ref();
    let contents = contents.as_ref();
    let program = contents.starts_with(b"MZ");
    let contents = if program {
        contents.to_vec()
    } else {
        String::from_utf8_lossy(contents)
            .replace("/usr/bin/env python3", "python")
            .replace("/usr/bin/python3", "python")
            .into_bytes()
    };
    publish(path, |staged| std::fs::write(staged, &contents));
    publish_runnable(path, program);
}

/// Publishes a copy of `source` at `path`.
#[cfg(windows)]
pub fn copy_executable(source: impl AsRef<Path>, path: impl AsRef<Path>) {
    let (source, path) = (source.as_ref(), path.as_ref());
    publish(path, |staged| std::fs::copy(source, staged).map(drop));
    let program = std::fs::read(path)
        .map(|bytes| bytes.starts_with(b"MZ"))
        .unwrap_or(false);
    publish_runnable(path, program);
}

/// Makes `path` runnable by its own name: a program gets a copy at
/// `path.exe`, and a script gets the shim there.
#[cfg(windows)]
fn publish_runnable(path: &Path, program: bool) {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return;
    }
    let mut runnable = path.as_os_str().to_owned();
    runnable.push(".exe");
    let runnable = std::path::PathBuf::from(runnable);
    let from = if program {
        path.to_path_buf()
    } else {
        shim().to_path_buf()
    };
    publish(&runnable, |staged| std::fs::copy(&from, staged).map(drop));
}

#[cfg(windows)]
fn publish(path: &Path, fill: impl FnOnce(&Path) -> std::io::Result<()>) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".staged.{}.{next}", std::process::id()));
    let staged = std::path::PathBuf::from(staged);
    fill(&staged).unwrap_or_else(|error| panic!("could not publish {}: {error}", path.display()));
    // Windows replaces no program that is running, but renames it, so a
    // running previous version moves aside and keeps running.
    if std::fs::rename(&staged, path).is_err() {
        let mut retired = path.as_os_str().to_owned();
        retired.push(format!(".retired.{}.{next}", std::process::id()));
        let _ = std::fs::rename(path, retired);
        std::fs::rename(&staged, path)
            .unwrap_or_else(|error| panic!("could not publish {}: {error}", path.display()));
    }
}

/// The shim, built once per test process with the `rustc` beside the cargo
/// that runs the tests.
#[cfg(windows)]
fn shim() -> &'static Path {
    static SHIM: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    SHIM.get_or_init(|| {
        let directory =
            std::env::temp_dir().join(format!("namedrop-sh-shim-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("shim.rs");
        std::fs::write(&source, SHIM_SOURCE.replace("{SH}", &git_sh())).unwrap();
        let rustc = std::env::var_os("CARGO")
            .map(|cargo| Path::new(&cargo).with_file_name("rustc.exe"))
            .filter(|rustc| rustc.exists())
            .unwrap_or_else(|| "rustc".into());
        let shim = directory.join("shim.exe");
        let output = std::process::Command::new(rustc)
            .args(["--edition", "2021", "-O", "-o"])
            .arg(&shim)
            .arg(&source)
            .output()
            .expect("rustc builds the test shim");
        assert!(
            output.status.success(),
            "could not build the test shim: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        shim
    })
}

/// Git for Windows' `sh`, which sets up the Unix tools its scripts run.
#[cfg(windows)]
fn git_sh() -> String {
    let candidates = std::env::var_os("ProgramFiles")
        .map(|programs| Path::new(&programs).join(r"Git\bin\sh.exe"))
        .into_iter()
        .chain(std::env::var_os("PATH").into_iter().flat_map(|path| {
            std::env::split_paths(&path)
                .map(|directory| directory.join("sh.exe"))
                .collect::<Vec<_>>()
        }));
    for candidate in candidates {
        if candidate.exists() {
            return candidate.display().to_string().replace('\\', "\\\\");
        }
    }
    panic!("tests on Windows run their scripts with Git for Windows' sh, which is not installed");
}

#[cfg(windows)]
const SHIM_SOURCE: &str = r##"
use std::{env, fs, io::{BufRead, BufReader}, process::{exit, Command}};

fn main() {
    let me = env::current_exe().unwrap();
    let script = me.with_extension("");
    let first = fs::File::open(&script)
        .ok()
        .and_then(|file| BufReader::new(file).lines().next())
        .and_then(Result::ok)
        .unwrap_or_default();
    // A shell script finds its directory from `$0` by its last `/`.
    let (interpreter, script) = if first.starts_with("#!") && first.contains("python") {
        ("python", script.into_os_string())
    } else {
        ("{SH}", script.to_string_lossy().replace('\\', "/").into())
    };
    match Command::new(interpreter).arg(&script).args(env::args_os().skip(1)).status() {
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("test shim for {script:?}: {error}");
            exit(127)
        }
    }
}
"##;

/// Publishes `contents` at `path` as an executable.
#[cfg(unix)]
pub fn write_executable(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
    let path = path.as_ref();
    let mut writer = publisher(r#"cat > "$staged" && chmod 755 "$staged""#, path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_ref())
        .unwrap();
    published(writer, path);
}

/// Publishes a copy of `source` at `path`, with the mode `source` has.
#[cfg(unix)]
pub fn copy_executable(source: impl AsRef<Path>, path: impl AsRef<Path>) {
    let path = path.as_ref();
    let copier = publisher(r#"cp "$2" "$staged""#, path)
        .arg(source.as_ref())
        .spawn()
        .unwrap();
    published(copier, path);
}

#[cfg(unix)]
fn publisher(fill: &str, path: &Path) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(format!(
            r#"staged="$1.staged.$$" && {fill} && mv -f "$staged" "$1""#
        ))
        .arg("publish-executable")
        .arg(path);
    command
}

#[cfg(unix)]
fn published(mut publisher: Child, path: &Path) {
    assert!(
        publisher.wait().unwrap().success(),
        "could not publish {}",
        path.display()
    );
}
