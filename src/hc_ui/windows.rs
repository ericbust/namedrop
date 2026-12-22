//! Windows-specific Herdr Desktop app discovery, path safety, and mod templates.

use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Component, Path, PathBuf},
};

/// Windows launcher mod template. Validates that `config.namedrop` names a local
/// absolute `.exe` path (never relative, UNC, verbatim, batch/cmd, or traversal)
/// and invokes it directly without a shell.
pub(super) const LAUNCHER_MAIN_JS: &str = r#"import { View, div } from "gpui-kit";
import { appHome, checking, closeOverlay, exec, focused, notify, props, readTextFile } from "herdr";

function isSafeWindowsExecutable(value) {
  return typeof value === "string"
    && /^[A-Za-z]:[\\/]/.test(value)
    && !/[\x00-\x1f"]/.test(value)
    && !value.split(/[\\/]/).includes("..")
    && /\.exe$/i.test(value);
}

export default class NamedropLauncher extends View {
  init(_props, cx) {
    if (checking()) return;
    const terminal = focused()?.terminal;
    const overlay = props()?.overlay;
    const app = appHome().replace(/[\\/]+$/, "");
    cx.spawn(async () => {
      try {
        if (!terminal || terminal.includes("/") || terminal.includes("\\")) throw new Error("Focus a local terminal first.");
        const text = await readTextFile(app + "/mods/namedrop-__ACTION__/config.json");
        const config = JSON.parse(text ?? "{}");
        if (!isSafeWindowsExecutable(config.namedrop)) {
          throw new Error("Namedrop config must contain an absolute Windows executable path. Repair the Herdr app installation.");
        }
        // Stay open until the action ends: the app drops a closed copy's callbacks, and with them the failure toast.
        const result = await exec(config.namedrop, ["hc", "action", "__ACTION__", "--terminal", terminal]);
        if (result.code !== 0) {
          let message;
          try { message = JSON.parse(result.stdout ?? "")?.error?.message; } catch {}
          throw new Error(typeof message === "string" && message.trim() ? message.trim()
            : result.stderr?.trim() || `Namedrop exited with status ${result.code}.`);
        }
      } catch (error) {
        notify({ title: "Namedrop: __TITLE__ failed", body: String(error.message ?? error), level: "error" });
      } finally {
        if (overlay) closeOverlay(overlay);
      }
    });
  }

  render() { return div(); }
}
"#;

/// Windows popup mod template. Accepts local drive-letter paths for `config.request`
/// and normalizes trailing slashes or backslashes on `appHome()`.
pub(super) const POPUP_MAIN_JS: &str = r#"import { View, div } from "gpui-kit";
import { appHome, checking, closeOverlay, notify, openOverlay, props, readTextFile, settings, terminalRows, terminals } from "herdr";

export function popupSize(settings) {
  const font = settings.font_size ?? 14;
  const padding = settings.terminal_padding ?? 0;
  const [vertical, horizontal] = Array.isArray(padding) ? padding : [padding, padding];
  // Layout px are designed at zoom 1; the app applies zoom to both overlay and terminal.
  // No glyph height is exposed: estimate columns at 0.6em and rows generously at 1.45em, so the
  // terminal, started at 80x24, only grows when the dialog shows it (a shrink scrolls the screen off).
  return {
    width: Math.ceil(84 * font * 0.6 * (settings.terminal_cell_width ?? 1) + 2 * horizontal),
    height: Math.ceil(26 * font * 1.45 * (settings.terminal_line_height ?? 1) + 2 * vertical),
  };
}

function isSafeWindowsPath(value) {
  return typeof value === "string"
    && /^[A-Za-z]:[\\/]/.test(value)
    && !/[\x00-\x1f"]/.test(value)
    && !value.split(/[\\/]/).includes("..");
}

// The app can still list a closed popup before learning about its replacement.
const RETRY_MS = 50;
const WAIT_MS = 2000;

export default class NamedropPopup extends View {
  init(_props, cx) {
    if (checking()) return;
    this.overlay = props()?.overlay;
    const app = appHome().replace(/[\\/]+$/, "");
    cx.spawn(async () => {
      let request;
      try {
        const config = JSON.parse(await readTextFile(app + "/mods/namedrop-popup/config.json") ?? "{}");
        if (this.closed) return;
        if (!isSafeWindowsPath(config.request)) {
          throw new Error("Namedrop popup config must contain an absolute Windows request path. Repair the Herdr app installation.");
        }
        request = JSON.parse(await readTextFile(config.request) ?? "{}");
        if (this.closed) return;
        if (typeof request.terminal !== "string" || !request.terminal || request.terminal.includes("/") || request.terminal.includes("\\")) {
          throw new Error("The Namedrop popup request does not address a local terminal in this Herdr app window.");
        }
      } catch (error) {
        this.fail(error);
        return;
      }
      this.deadline = Date.now() + WAIT_MS;
      this.scan(cx, request);
    });
  }

  scan(cx, request) {
    if (this.closed) return;
    try {
      const terminal = terminals().find((terminal) => terminal.address === request.terminal && terminal.state === "live");
      if (!terminal && Date.now() < this.deadline) {
        cx.timer.after(RETRY_MS, (cx) => this.scan(cx, request));
        return;
      }
      // Namedrop confirms the view and reports a screen that never appears.
      if (terminal && terminalRows(request.terminal, 0, 0) === null) {
        openOverlay({ kind: "dialog", ...popupSize(settings()), layout: { type: "block", content: { terminal: request.terminal } } });
      }
    } catch (error) {
      this.fail(error);
      return;
    }
    this.finish();
  }

  fail(error) {
    if (this.closed) return;
    try {
      notify({ title: "Namedrop: popup failed", body: String(error.message ?? error), level: "error" });
    } finally {
      this.finish();
    }
  }

  finish() {
    if (this.closed) return;
    this.closed = true;
    if (this.overlay) closeOverlay(this.overlay);
  }

  close() { this.closed = true; }

  render() { return div(); }
}
"#;

/// Strips the `\\?\` verbatim prefix from plain local drive-letter paths (`\\?\C:\...`).
/// Leaves UNC verbatim paths (`\\?\UNC\...`) and other forms untouched so validation rejects them.
pub(crate) fn strip_verbatim_drive(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == br":\" {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Whether `text` is a local absolute Windows drive-letter path without quotes,
/// control characters, or parent-directory traversal segments.
pub(super) fn is_safe_windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return false;
    }
    if bytes.iter().any(|&b| b < 0x20 || b == b'"') {
        return false;
    }
    !text.split(['\\', '/']).any(|segment| segment == "..")
}

pub(super) fn validate_launcher_path(path: &Path) -> Result<(), String> {
    let text = path.to_str().ok_or_else(|| {
        format!(
            "Namedrop launcher path is not valid UTF-8: {}",
            path.display()
        )
    })?;
    if !is_safe_windows_path(text) {
        return Err(format!(
            "Namedrop launcher path must be an absolute local Windows path without quotes, control characters, or '..': {}",
            path.display()
        ));
    }
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(format!(
            "Namedrop launcher path must name a .exe executable: {}",
            path.display()
        ));
    }
    Ok(())
}

pub(super) fn validate_state_path(path: &Path) -> Result<(), String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("Namedrop state path is not valid UTF-8: {}", path.display()))?;
    if !is_safe_windows_path(text) {
        return Err(format!(
            "Namedrop state path must be an absolute local Windows path without quotes, control characters, or '..': {}",
            path.display()
        ));
    }
    Ok(())
}

/// Resolves the user home directory from `HOME` then `USERPROFILE` without reading
/// the Windows Registry (`HKCU`/`HKLM`) or system known-folder APIs.
pub(super) fn home_dir(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    for name in ["HOME", "USERPROFILE"] {
        if let Some(value) = get(name).filter(|v| !v.is_empty()) {
            let path = strip_verbatim_drive(PathBuf::from(value));
            let absolute = {
                #[cfg(windows)]
                {
                    path.is_absolute() && path.to_str().is_some_and(is_safe_windows_path)
                }
                #[cfg(not(windows))]
                {
                    path.to_str().is_some_and(is_safe_windows_path)
                }
            };
            if absolute {
                return Some(path);
            }
        }
    }
    None
}

fn split_windows_path(raw: &OsStr) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        std::env::split_paths(raw)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect()
    }
    #[cfg(not(windows))]
    {
        raw.to_string_lossy()
            .split(';')
            .map(|entry| entry.trim_matches('"'))
            .filter(|entry| !entry.is_empty())
            .map(PathBuf::from)
            .collect()
    }
}

fn same_candidate(left: &Path, right: &Path) -> bool {
    match (left.to_str(), right.to_str()) {
        (Some(left), Some(right)) => {
            left.len() == right.len()
                && left.bytes().zip(right.bytes()).all(|(a, b)| {
                    a.eq_ignore_ascii_case(&b) || matches!((a, b), (b'/', b'\\') | (b'\\', b'/'))
                })
        }
        _ => left == right,
    }
}

/// Candidate `herdr-app.exe` locations on Windows, independent of the Windows Registry.
/// Order: `HERDR_APP_BIN_PATH`, `PATH`, `%LOCALAPPDATA%\Programs\herdr-app\herdr-app.exe`
/// (as installed by `app.ps1`), then `HOME` and `USERPROFILE` fallbacks.
pub(super) fn app_candidates(get: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push_unique = |candidate: PathBuf| {
        let normalized = strip_verbatim_drive(candidate);
        let already = candidates
            .iter()
            .any(|existing: &PathBuf| same_candidate(existing, &normalized));
        if !already {
            candidates.push(normalized);
        }
    };
    if let Some(explicit) = get("HERDR_APP_BIN_PATH").filter(|v| !v.is_empty()) {
        push_unique(PathBuf::from(explicit));
    }
    if let Some(path) = get("PATH").filter(|v| !v.is_empty()) {
        for dir in split_windows_path(&path) {
            push_unique(dir.join("herdr-app.exe"));
        }
    }
    if let Some(local) = get("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        push_unique(
            PathBuf::from(local)
                .join("Programs")
                .join("herdr-app")
                .join("herdr-app.exe"),
        );
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Some(base) = get(var).filter(|v| !v.is_empty()).map(PathBuf::from) {
            push_unique(
                base.join("AppData")
                    .join("Local")
                    .join("Programs")
                    .join("herdr-app")
                    .join("herdr-app.exe"),
            );
            push_unique(base.join(".local").join("bin").join("herdr-app.exe"));
        }
    }
    candidates
}

fn parse_pathext(raw: Option<&OsStr>) -> Vec<String> {
    let text = raw
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let parsed: Vec<String> = text
        .split(';')
        .map(str::trim)
        .filter(|ext| ext.starts_with('.') && ext.len() > 1)
        .map(str::to_ascii_lowercase)
        .collect();
    if parsed.is_empty() {
        vec![
            ".com".to_owned(),
            ".exe".to_owned(),
            ".bat".to_owned(),
            ".cmd".to_owned(),
        ]
    } else {
        parsed
    }
}

fn runnable_candidate(path: &Path, extensions: &[String]) -> Option<PathBuf> {
    let is_file = |candidate: &Path| fs::metadata(candidate).is_ok_and(|m| m.is_file());
    if let Some(ext) = path.extension() {
        let ext = format!(".{}", ext.to_string_lossy().to_ascii_lowercase());
        return (extensions.contains(&ext) && is_file(path)).then(|| path.to_path_buf());
    }
    let exe_first = std::iter::once(".exe")
        .filter(|ext| extensions.iter().any(|entry| entry == ext))
        .chain(
            extensions
                .iter()
                .map(String::as_str)
                .filter(|ext| *ext != ".exe"),
        );
    exe_first.into_iter().find_map(|ext| {
        let mut candidate = path.as_os_str().to_owned();
        candidate.push(ext);
        let candidate = PathBuf::from(candidate);
        is_file(&candidate).then_some(candidate)
    })
}

pub(super) fn app_binary(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let pathext = get("PATHEXT");
    let extensions = parse_pathext(pathext.as_deref());
    app_candidates(&get)
        .into_iter()
        .find_map(|path| runnable_candidate(&path, &extensions))
}

/// Compares two Windows paths component-wise case-insensitively, falling back to
/// canonical identity when both exist.
pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    if left == right || crate::installed_runtime::packages::same(left, right) {
        return true;
    }
    let left_components: Vec<_> = left.components().collect();
    let right_components: Vec<_> = right.components().collect();
    if left_components.len() != right_components.len() {
        return false;
    }
    left_components
        .iter()
        .zip(&right_components)
        .all(|(a, b)| match (a, b) {
            (Component::Normal(a), Component::Normal(b)) => match (a.to_str(), b.to_str()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => a == b,
            },
            (Component::Prefix(a), Component::Prefix(b)) => {
                match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => a == b,
                }
            }
            _ => a == b,
        })
}

#[cfg(windows)]
pub(super) fn same_directory(left: &Path, right: &Path) -> bool {
    use crate::platform::fs::{O_DIRECTORY, OpenOptionsExt};
    if crate::installed_runtime::packages::same(left, right) {
        return true;
    }
    let open = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_DIRECTORY)
            .open(path)
    };
    open(left)
        .ok()
        .zip(open(right).ok())
        .is_some_and(|(left, right)| crate::platform::fs::same_file(&left, &right).unwrap_or(false))
}

#[cfg(windows)]
pub(super) fn resolve_launcher() -> Result<PathBuf, String> {
    let launcher = strip_verbatim_drive(crate::runtime_executable()?);
    validate_launcher_path(&launcher)?;
    if !fs::symlink_metadata(&launcher).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "The Namedrop executable {} is missing or is not a regular file.",
            launcher.display()
        ));
    }
    Ok(launcher)
}

#[cfg(windows)]
pub(super) fn resolve_refresh_launcher(record: &serde_json::Value) -> Result<PathBuf, String> {
    if let Some(recorded) = record["launcher"].as_str() {
        let path = strip_verbatim_drive(PathBuf::from(recorded));
        if validate_launcher_path(&path).is_ok()
            && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            return Ok(path);
        }
    }
    resolve_launcher()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "nd-hc-win-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let root = crate::platform::fs::canonicalize(&root).unwrap_or(root);
            Self(root)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn env_lookup<'a>(
        vars: &'a BTreeMap<&'static str, OsString>,
    ) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn windows_path_and_launcher_validation_rejects_unsafe_paths() {
        assert_eq!(
            strip_verbatim_drive(PathBuf::from(r"\\?\C:\Users\alice\namedrop.exe")),
            PathBuf::from(r"C:\Users\alice\namedrop.exe")
        );
        assert_eq!(
            strip_verbatim_drive(PathBuf::from(r"\\?\UNC\server\share\namedrop.exe")),
            PathBuf::from(r"\\?\UNC\server\share\namedrop.exe")
        );

        for good in [
            r"C:\Users\alice\NamedropBeta\bin\namedrop.exe",
            r"D:/Program Files/Namedrop/namedrop.EXE",
            "C:\\Users\\caf\u{00e9}\\100% dir\\namedrop.exe",
        ] {
            assert!(validate_launcher_path(Path::new(good)).is_ok(), "{good}");
            assert!(validate_state_path(Path::new(good)).is_ok(), "{good}");
        }

        for bad_launcher in [
            "namedrop.exe",
            r"C:relative\namedrop.exe",
            "/usr/local/bin/namedrop",
            r"\\server\share\namedrop.exe",
            "//server/share/namedrop.exe",
            r"\\?\C:\Users\alice\namedrop.exe",
            r"\\.\pipe\herdr",
            r"C:\Users\alice\..\bob\namedrop.exe",
            r"C:\Users\alice\bin\namedrop.cmd",
            r"C:\Users\alice\bin\namedrop.bat",
            r"C:\Users\alice\bin\namedrop",
            "C:\\Users\\bad\"quote\\namedrop.exe",
            "C:\\Users\\bad\nline\\namedrop.exe",
        ] {
            assert!(
                validate_launcher_path(Path::new(bad_launcher)).is_err(),
                "must reject {bad_launcher:?}"
            );
        }

        for bad_state in [
            "relative",
            r"C:state",
            "/unix/state",
            r"\\server\share\state",
            r"C:\a\..\b\state",
            "C:\\bad\"state",
            "C:\\bad\rstate",
        ] {
            assert!(
                validate_state_path(Path::new(bad_state)).is_err(),
                "must reject state {bad_state:?}"
            );
        }
    }

    #[test]
    fn windows_home_dir_is_hk_independent_and_prefers_home_then_userprofile() {
        let mut vars = BTreeMap::new();
        assert_eq!(home_dir(env_lookup(&vars)), None);

        vars.insert("USERPROFILE", OsString::from(r"C:\Users\alice"));
        assert_eq!(
            home_dir(env_lookup(&vars)),
            Some(PathBuf::from(r"C:\Users\alice"))
        );

        vars.insert("HOME", OsString::from(""));
        assert_eq!(
            home_dir(env_lookup(&vars)),
            Some(PathBuf::from(r"C:\Users\alice"))
        );

        vars.insert("HOME", OsString::from("relative"));
        assert_eq!(
            home_dir(env_lookup(&vars)),
            Some(PathBuf::from(r"C:\Users\alice"))
        );

        vars.insert("HOME", OsString::from(r"D:\Isolated\Home"));
        assert_eq!(
            home_dir(env_lookup(&vars)),
            Some(PathBuf::from(r"D:\Isolated\Home"))
        );

        vars.clear();
        vars.insert("USERPROFILE", OsString::from(r"\\server\share\alice"));
        assert_eq!(home_dir(env_lookup(&vars)), None);
    }

    #[test]
    fn windows_app_candidates_follow_precedence_and_deduplicate_without_macos_paths() {
        let vars = BTreeMap::from([
            (
                "HERDR_APP_BIN_PATH",
                OsString::from(r"D:\override\herdr-app.exe"),
            ),
            ("PATH", OsString::from(r";C:\path-one;;C:\path-two;")),
            (
                "LOCALAPPDATA",
                OsString::from(r"C:\Users\Alice\AppData\Local"),
            ),
            ("USERPROFILE", OsString::from(r"C:\Users\alice")),
            ("HOME", OsString::from(r"C:\Users\Alice")),
        ]);
        let found = app_candidates(env_lookup(&vars));
        assert_eq!(
            found,
            vec![
                PathBuf::from(r"D:\override\herdr-app.exe"),
                PathBuf::from(r"C:\path-one").join("herdr-app.exe"),
                PathBuf::from(r"C:\path-two").join("herdr-app.exe"),
                PathBuf::from(r"C:\Users\Alice\AppData\Local")
                    .join("Programs")
                    .join("herdr-app")
                    .join("herdr-app.exe"),
                PathBuf::from(r"C:\Users\Alice")
                    .join(".local")
                    .join("bin")
                    .join("herdr-app.exe"),
            ]
        );
        assert!(
            !found
                .iter()
                .any(|p| p.to_string_lossy().contains("/Applications/Herdr.app"))
        );
    }

    #[test]
    fn windows_app_binary_finds_herdr_app_exe_across_env_and_rejects_non_runnable() {
        let root = TempDir::new("binary");
        let local_app = root
            .0
            .join("profile")
            .join("AppData")
            .join("Local")
            .join("Programs")
            .join("herdr-app")
            .join("herdr-app.exe");
        fs::create_dir_all(local_app.parent().unwrap()).unwrap();
        fs::write(&local_app, b"MZ").unwrap();

        // Works with USERPROFILE alone (no HOME, no LOCALAPPDATA, no registry).
        let mut vars = BTreeMap::from([("USERPROFILE", root.0.join("profile").into_os_string())]);
        assert_eq!(app_binary(env_lookup(&vars)), Some(local_app.clone()));

        // LOCALAPPDATA Programs\herdr-app\herdr-app.exe outranks USERPROFILE fallback.
        let explicit_local = root
            .0
            .join("local")
            .join("Programs")
            .join("herdr-app")
            .join("herdr-app.exe");
        fs::create_dir_all(explicit_local.parent().unwrap()).unwrap();
        fs::write(&explicit_local, b"MZ").unwrap();
        vars.insert("LOCALAPPDATA", root.0.join("local").into_os_string());
        assert_eq!(app_binary(env_lookup(&vars)), Some(explicit_local.clone()));

        // PATH outranks LOCALAPPDATA.
        let path_dir = root.0.join("path-bin");
        let path_exe = path_dir.join("herdr-app.exe");
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(&path_exe, b"MZ").unwrap();
        vars.insert("PATH", path_dir.into_os_string());
        assert_eq!(app_binary(env_lookup(&vars)), Some(path_exe.clone()));

        // HERDR_APP_BIN_PATH outranks PATH; non-runnable .txt is skipped.
        let txt = root.0.join("not-runnable.txt");
        fs::write(&txt, b"hello").unwrap();
        vars.insert("HERDR_APP_BIN_PATH", txt.into_os_string());
        assert_eq!(app_binary(env_lookup(&vars)), Some(path_exe.clone()));

        // Extensionless HERDR_APP_BIN_PATH resolves to sibling .exe.
        let override_exe = root.0.join("custom-herdr.exe");
        fs::write(&override_exe, b"MZ").unwrap();
        vars.insert(
            "HERDR_APP_BIN_PATH",
            root.0.join("custom-herdr").into_os_string(),
        );
        assert_eq!(app_binary(env_lookup(&vars)), Some(override_exe));

        // Explicit .cmd override works under default PATHEXT and is rejected if PATHEXT excludes .cmd.
        let cmd_stub = root.0.join("stub.cmd");
        fs::write(&cmd_stub, "@echo off\r\n").unwrap();
        vars.insert("HERDR_APP_BIN_PATH", cmd_stub.clone().into_os_string());
        assert_eq!(app_binary(env_lookup(&vars)), Some(cmd_stub));
        vars.insert("PATHEXT", OsString::from(".EXE"));
        assert_eq!(app_binary(env_lookup(&vars)), Some(path_exe));

        // Directory named herdr-app.exe is ignored.
        let dir_fake = root.0.join("dir-fake.exe");
        fs::create_dir_all(&dir_fake).unwrap();
        vars.clear();
        vars.insert("HERDR_APP_BIN_PATH", dir_fake.into_os_string());
        assert_eq!(app_binary(env_lookup(&vars)), None);
    }

    #[test]
    fn windows_js_templates_validate_windows_paths_and_keep_action_contract() {
        assert!(LAUNCHER_MAIN_JS.contains("isSafeWindowsExecutable"));
        assert!(LAUNCHER_MAIN_JS.contains(r"/^[A-Za-z]:[\\/]/"));
        assert!(LAUNCHER_MAIN_JS.contains(r"/\.exe$/i"));
        assert!(LAUNCHER_MAIN_JS.contains(r#"appHome().replace(/[\\/]+$/, "")"#));
        assert!(
            LAUNCHER_MAIN_JS.contains(r#""hc", "action", "__ACTION__", "--terminal", terminal"#)
        );
        assert!(!LAUNCHER_MAIN_JS.contains("nextCommand"));

        assert!(POPUP_MAIN_JS.contains("isSafeWindowsPath"));
        assert!(POPUP_MAIN_JS.contains(r"/^[A-Za-z]:[\\/]/"));
        assert!(POPUP_MAIN_JS.contains(r#"appHome().replace(/[\\/]+$/, "")"#));
        assert!(POPUP_MAIN_JS.contains("popupSize"));
    }

    #[test]
    fn same_path_compares_windows_casing_without_equating_different_paths() {
        assert!(same_path(
            Path::new(r"C:\Users\Alice\app\mods\namedrop-name"),
            Path::new(r"c:\users\alice\app\mods\namedrop-name"),
        ));
        assert!(!same_path(
            Path::new(r"C:\Users\Alice\app\mods\namedrop-name"),
            Path::new(r"C:\Users\Bob\app\mods\namedrop-name"),
        ));
    }

    #[cfg(windows)]
    mod windows_install_tests {
        use super::*;
        use crate::{
            InheritedDirectories,
            hc_ui::{
                install::{
                    self, DEFAULT_KEYS, LAUNCHER_ACTIONS, app_home_from, key_binding,
                    launcher_files, popup_files, read_json, run_install,
                },
                shortcuts_with,
            },
            mux::home::{Claimed, Inherited},
        };
        use serde_json::{Value, json};
        use std::io;

        #[derive(Default)]
        struct TestInherited {
            vars: BTreeMap<String, OsString>,
        }
        impl TestInherited {
            fn set(&mut self, key: &str, value: impl Into<OsString>) {
                self.vars.insert(key.into(), value.into());
            }
        }
        impl Inherited for TestInherited {
            fn var(&self, name: &str) -> Option<OsString> {
                self.vars.get(name).cloned()
            }
            fn id(&self) -> u32 {
                std::process::id()
            }
            fn ancestors(&self) -> Vec<u32> {
                Vec::new()
            }
            fn peer(&self, _: &Path) -> io::Result<u32> {
                Err(io::ErrorKind::NotFound.into())
            }
            fn claimed(&self, _: &Path, _: &str) -> Result<Claimed, String> {
                unreachable!()
            }
            fn incarnation(&self, _: u32) -> Option<String> {
                None
            }
        }

        #[test]
        fn windows_launcher_and_popup_files_embed_windows_paths() {
            let launcher = Path::new(r"C:\Users\alice\NamedropBeta\bin\namedrop.exe");
            for (action, title) in LAUNCHER_ACTIONS {
                let files = launcher_files(action, launcher);
                assert_eq!(files.len(), 3);
                assert!(files[0].1.contains("isSafeWindowsExecutable"));
                assert!(
                    files[0]
                        .1
                        .contains(&format!("\"hc\", \"action\", \"{action}\""))
                );
                assert!(!files[0].1.contains("__ACTION__"));
                assert!(!files[0].1.contains("__TITLE__"));
                let manifest: Value = serde_json::from_str(&files[1].1).unwrap();
                assert_eq!(manifest["place"], "none");
                assert_eq!(manifest["overlay"], json!({"width":1,"height":1}));
                assert_eq!(
                    manifest["palette"],
                    json!([{"title":format!("Namedrop: {title}"),"command":"mod.open","args":{"name":format!("namedrop-{action}")}}])
                );
                let config: Value = serde_json::from_str(&files[2].1).unwrap();
                assert_eq!(config, json!({"namedrop": launcher}));
            }

            let state = Path::new(r"C:\Users\alice\state with spaces");
            let popup = popup_files(state);
            assert_eq!(popup.len(), 3);
            assert!(popup[0].1.contains("isSafeWindowsPath"));
            assert_eq!(
                serde_json::from_str::<Value>(&popup[1].1).unwrap(),
                json!({"place":"none","overlay":{"width":1,"height":1}})
            );
            assert_eq!(
                serde_json::from_str::<Value>(&popup[2].1).unwrap(),
                json!({"request": r"C:\Users\alice\state with spaces\hc\popup-request.json"})
            );
        }

        #[test]
        fn windows_app_home_precedence_and_empty_fallthrough() {
            let home = Path::new(r"C:\Users\alice");
            assert_eq!(
                app_home_from(home, |_| None).unwrap(),
                PathBuf::from(r"C:\Users\alice\.config\herdr-app")
            );
            assert_eq!(
                app_home_from(home, |k| (k == "HERDR_APP_HOME")
                    .then(|| OsString::from("")))
                .unwrap(),
                PathBuf::from(r"C:\Users\alice\.config\herdr-app")
            );
            assert_eq!(
                app_home_from(home, |k| (k == "XDG_CONFIG_HOME")
                    .then(|| OsString::from(r"D:\xdg")))
                .unwrap(),
                PathBuf::from(r"D:\xdg\herdr-app")
            );
            assert_eq!(
                app_home_from(home, |k| match k {
                    "HERDR_APP_HOME" => Some(OsString::from(r"D:\herdr-app")),
                    "XDG_CONFIG_HOME" => Some(OsString::from(r"D:\xdg")),
                    _ => None,
                })
                .unwrap(),
                PathBuf::from(r"D:\herdr-app")
            );
            assert!(
                app_home_from(home, |k| (k == "HERDR_APP_HOME")
                    .then(|| OsString::from("relative")))
                .is_err()
            );
        }

        #[test]
        fn windows_same_directory_distinguishes_two_real_directories() {
            let root = TempDir::new("samedir");
            let a = root.0.join("app-a");
            let b = root.0.join("app-b");
            fs::create_dir_all(&a).unwrap();
            fs::create_dir_all(&b).unwrap();
            assert!(same_directory(&a, &a));
            assert!(!same_directory(&a, &b));
        }

        #[test]
        fn windows_run_install_uses_userprofile_generates_hooks_cmd_shortcuts_and_uninstalls() {
            let root = TempDir::new("run-install");
            let home = root.0.join("profile");
            let state = root.0.join("state");
            let app = home.join(".config").join("herdr-app");
            fs::create_dir_all(&app).unwrap();
            fs::write(
                app.join("keys.json"),
                r#"{"global":{"alt-shift-i":"person.action","ctrl-k":"keep"},"terminal":{"ctrl-c":"copy"}}"#,
            )
            .unwrap();

            let mut inherited = TestInherited::default();
            inherited.set("USERPROFILE", home.as_os_str());
            let dirs = InheritedDirectories::default();

            // Requires confirmation; no longer rejected on Windows.
            let unconfirmed = run_install(&state, &dirs, &inherited, false, json!({})).unwrap_err();
            assert!(
                unconfirmed.contains("confirmed"),
                "unexpected error: {unconfirmed}"
            );
            assert!(!unconfirmed.contains("Unix sockets"));

            let installed =
                run_install(&state, &dirs, &inherited, false, json!({"confirmed": true})).unwrap();
            assert_eq!(installed["host"], "hc");
            assert_eq!(installed["confirmed"], true);
            assert_eq!(installed["modules"].as_array().unwrap().len(), 11);

            // Launcher modules, popup module, and keys are written.
            let expected_exe = resolve_launcher().unwrap();
            for (action, _) in LAUNCHER_ACTIONS {
                let dir = app.join("mods").join(format!("namedrop-{action}"));
                assert!(dir.join("main.js").is_file());
                assert!(dir.join("mod.json").is_file());
                let cfg: Value =
                    serde_json::from_slice(&fs::read(dir.join("config.json")).unwrap()).unwrap();
                assert_eq!(cfg["namedrop"], json!(expected_exe));
            }
            let popup_cfg: Value = serde_json::from_slice(
                &fs::read(app.join("mods").join("namedrop-popup").join("config.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                popup_cfg["request"],
                json!(state.join("hc").join("popup-request.json"))
            );

            // Windows .cmd shell launcher and PowerShell hooks are generated.
            let cmd = home.join(".local").join("bin").join("namedrop.cmd");
            assert!(cmd.is_file());
            let expected_name = expected_exe.file_name().unwrap().to_str().unwrap();
            let cmd_text = fs::read_to_string(&cmd).unwrap();
            assert!(cmd_text.contains(expected_name));
            assert!(cmd_text.contains("--plugin-state"));

            for skill_dir in [
                home.join(".agents").join("skills").join("namedrop"),
                home.join(".claude").join("skills").join("namedrop"),
            ] {
                assert!(skill_dir.join("SKILL.md").is_file());
                assert!(
                    fs::read_to_string(skill_dir.join("SKILL.md"))
                        .unwrap()
                        .contains("Herdr app terminals")
                );
                let hooks_json =
                    fs::read_to_string(skill_dir.join("hooks").join("hooks.json")).unwrap();
                assert!(hooks_json.contains("powershell.exe"));
                for script in [
                    "user-prompt-submit.ps1",
                    "session-start.ps1",
                    "subagent.ps1",
                    "stop.ps1",
                ] {
                    let path = skill_dir.join("scripts").join(script);
                    assert!(path.is_file(), "missing {}", path.display());
                    let text = fs::read_to_string(&path).unwrap();
                    assert!(text.contains(expected_name));
                }
            }

            // Shortcuts report works via USERPROFILE fallback without HOME.
            let shortcuts = shortcuts_with(None, |name| inherited.var(name));
            assert_eq!(shortcuts["status"], "hc_module");
            assert_eq!(shortcuts["keys"][0]["status"], "shadowed");
            assert_eq!(shortcuts["keys"][1]["status"], "in_effect");
            assert_eq!(
                shortcuts["keys"].as_array().unwrap().len(),
                DEFAULT_KEYS.len()
            );

            // Second install is idempotent.
            let keys_before = fs::read(app.join("keys.json")).unwrap();
            let hook_before = fs::read(
                home.join(".agents")
                    .join("skills")
                    .join("namedrop")
                    .join("scripts")
                    .join("session-start.ps1"),
            )
            .unwrap();
            run_install(&state, &dirs, &inherited, false, json!({"confirmed": true})).unwrap();
            assert_eq!(fs::read(app.join("keys.json")).unwrap(), keys_before);
            assert_eq!(
                fs::read(
                    home.join(".agents")
                        .join("skills")
                        .join("namedrop")
                        .join("scripts")
                        .join("session-start.ps1")
                )
                .unwrap(),
                hook_before
            );

            // Moving HERDR_APP_HOME cleans up the previous app directory on Windows.
            let app_two = root.0.join("app-two");
            inherited.set("HERDR_APP_HOME", app_two.as_os_str());
            run_install(&state, &dirs, &inherited, false, json!({"confirmed": true})).unwrap();
            assert!(!app.join("mods").join("namedrop-name").exists());
            assert!(
                app_two
                    .join("mods")
                    .join("namedrop-name")
                    .join("main.js")
                    .is_file()
            );
            let old_keys = read_json(&app.join("keys.json")).unwrap();
            assert_eq!(old_keys["global"]["alt-shift-i"], "person.action");
            assert!(old_keys["global"].get("alt-shift-m").is_none());

            // Removal removes owned mods, owned keys, cmd launcher, and agent hooks while preserving state.
            let mut app_two_keys = read_json(&app_two.join("keys.json")).unwrap();
            app_two_keys["global"]["alt-shift-m"] = json!("person.edited");
            fs::write(app_two.join("keys.json"), app_two_keys.to_string()).unwrap();

            let removed =
                run_install(&state, &dirs, &inherited, true, json!({"confirmed": true})).unwrap();
            assert_eq!(removed["removed"], true);
            assert_eq!(removed["packages_removed"], true);
            assert_eq!(removed["state_preserved"], true);
            assert!(!app_two.join("mods").join("namedrop-name").exists());
            assert!(!cmd.exists());
            assert!(
                !home
                    .join(".agents")
                    .join("skills")
                    .join("namedrop")
                    .exists()
            );
            assert!(
                !home
                    .join(".claude")
                    .join("skills")
                    .join("namedrop")
                    .exists()
            );
            assert!(state.is_dir());
            let remaining_keys = read_json(&app_two.join("keys.json")).unwrap();
            assert_eq!(remaining_keys["global"]["alt-shift-m"], "person.edited");
            assert!(remaining_keys["global"].get("alt-shift-d").is_none());
            assert_eq!(
                run_install(&state, &dirs, &inherited, true, json!({"confirmed": true})).unwrap()["removed"],
                false
            );
        }

        #[test]
        fn windows_uninstall_with_coexisting_rex_refreshes_windows_hooks_with_exe_launcher() {
            let root = TempDir::new("coexist-rex");
            let home = root.0.join("profile");
            let state = root.0.join("state");
            let app = root.0.join("app");
            let launcher = root.0.join("bin").join("namedrop.exe");
            fs::create_dir_all(launcher.parent().unwrap()).unwrap();
            fs::write(&launcher, b"MZ").unwrap();
            fs::create_dir_all(home.join(".config").join("namedrop")).unwrap();
            fs::write(
                home.join(".config").join("namedrop").join("rex.json"),
                json!({"state": state}).to_string(),
            )
            .unwrap();

            let dirs = InheritedDirectories::default();
            install::install_files_with_source(&home, &state, &app, &launcher, None, &dirs)
                .unwrap();

            let mut inherited = TestInherited::default();
            inherited.set("USERPROFILE", home.as_os_str());
            inherited.set("HERDR_APP_HOME", app.as_os_str());

            let removed =
                run_install(&state, &dirs, &inherited, true, json!({"confirmed": true})).unwrap();
            assert_eq!(removed["removed"], true);
            assert_eq!(removed["packages_removed"], false);

            // Surviving Rex packages keep Windows PowerShell hooks pointing to the .exe launcher.
            let session_hook = fs::read_to_string(
                home.join(".agents")
                    .join("skills")
                    .join("namedrop")
                    .join("scripts")
                    .join("session-start.ps1"),
            )
            .unwrap();
            assert!(session_hook.contains(r"\bin\namedrop.exe"));
            assert!(!session_hook.contains("runtime/namedrop"));
            assert_eq!(
                read_json(&app.join("keys.json"))
                    .unwrap()
                    .get("global")
                    .and_then(|g| g.get("alt-shift-i")),
                None
            );
            assert_eq!(key_binding("name")["command"], "mod.open");
        }
    }
}
