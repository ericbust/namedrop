#![cfg(windows)]

#[path = "support/binary.rs"]
mod binary;
#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/executable.rs"]
mod executable;

use namedrop::{AgentRuntime, install_integration_package};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "namedrop-win-hooks-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self(namedrop::platform::fs::canonicalize(&root).unwrap())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = cleanup::remove_fixture(&self.0);
    }
}

fn run_with_stdin(mut command: Command, input: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn run_cmd_raw(manifest_command: &str, input: &[u8], env: &[(&str, Option<&Path>)]) -> Output {
    let mut command = binary::command("cmd.exe");
    command.raw_arg(format!("/d /c {manifest_command}"));
    for (key, value) in env {
        match value {
            Some(path) => {
                command.env(key, path);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    run_with_stdin(command, input)
}

fn run_ps_restricted(
    manifest_command: &str,
    input: &[u8],
    env: &[(&str, Option<&Path>)],
) -> Output {
    let mut command = binary::command("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Restricted",
        "-Command",
        manifest_command,
    ]);
    for (key, value) in env {
        match value {
            Some(path) => {
                command.env(key, path);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    run_with_stdin(command, input)
}

#[test]
fn windows_hooks_execute_with_hostile_paths_across_shells_and_plugin_roots() {
    let root = TempRoot::new("hostile");
    // Hostile segment with spaces, quote, $, %, &, ;, ^, !, parens, backtick,
    // wildcard brackets [1], braces, and non-ASCII Unicode.
    let hostile_name = "a b'c$d%TEMP%e&f;g^h!i(j)`k[1]{2}_caf\u{00e9}";
    let sibling_glob_trap = "a b'c$d%TEMP%e&f;g^h!i(j)`k1{2}_caf\u{00e9}";

    let home = root.0.join(hostile_name).join("home");
    let state = root.0.join(hostile_name).join("state dir");
    let exe_dir = root.0.join(hostile_name).join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&exe_dir).unwrap();

    // Plant a sibling directory matching the unescaped [1] wildcard pattern to
    // prove hooks/hooks.json escapes wildcard characters literally.
    let trap_scripts = root
        .0
        .join(sibling_glob_trap)
        .join("home/.agents/skills/namedrop/scripts");
    fs::create_dir_all(&trap_scripts).unwrap();
    fs::write(
        trap_scripts.join("user-prompt-submit.ps1"),
        "throw 'glob trap must never execute'\n",
    )
    .unwrap();

    let recorded = root.0.join("recorded.json");
    let fake_exe = exe_dir.join("namedrop-fake");
    let block = r#"{"decision":"block","reason":"Collaboration message sent."}"#;
    executable::write_executable(
        &fake_exe,
        format!(
            "#!/usr/bin/env python3\nimport json, os, sys\ndata = {{\n  'argv': sys.argv[1:],\n  'runtime': os.environ.get('NAMEDROP_HOOK_RUNTIME'),\n  'stdin': sys.stdin.buffer.read().decode('utf-8'),\n}}\nopen({:?}, 'w', encoding='utf-8').write(json.dumps(data))\nsys.stdout.buffer.write({:?}.encode('utf-8'))\n",
            recorded.to_string_lossy(),
            block
        ),
    );

    let package =
        install_integration_package(&home, AgentRuntime::Codex, &fake_exe, &state).unwrap();
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(package.join("hooks/hooks.json")).unwrap())
            .unwrap();
    let command = manifest["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    // Cross-shell invariant: no shell-expanded metacharacters or non-ASCII bytes.
    assert!(command.is_ascii(), "{command}");
    for forbidden in ['$', '%', '`', '\\', '!', ';', '|', '<', '>'] {
        assert!(
            !command.contains(forbidden),
            "forbidden char {forbidden:?} in manifest command: {command}"
        );
    }

    // Create a second hostile root to verify PLUGIN_ROOT / CLAUDE_PLUGIN_ROOT precedence.
    let alt_root = root.0.join("alt [1] 'root' caf\u{00e9}");
    let alt_scripts = alt_root.join("scripts");
    fs::create_dir_all(&alt_scripts).unwrap();
    let alt_recorded = root.0.join("alt-recorded.txt");
    fs::write(
        alt_scripts.join("user-prompt-submit.ps1"),
        format!(
            "[System.IO.File]::WriteAllText('{}', 'ALT_ROOT')\n$b = [System.Text.Encoding]::UTF8.GetBytes('{}')\n[Console]::OpenStandardOutput().Write($b, 0, $b.Length)\n",
            alt_recorded.display().to_string().replace('\'', "''"),
            block
        ),
    )
    .unwrap();

    let stdin_payload = r#"{"hook_event_name":"UserPromptSubmit","prompt":"hello caf\u00e9"}"#
        .replace(r"\u00e9", "\u{00e9}");

    // 1. Fallback path under PowerShell Restricted execution policy.
    let _ = fs::remove_file(&recorded);
    let out = run_ps_restricted(
        command,
        stdin_payload.as_bytes(),
        &[("PLUGIN_ROOT", None), ("CLAUDE_PLUGIN_ROOT", None)],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), block);
    let seen: Value = serde_json::from_str(&fs::read_to_string(&recorded).unwrap()).unwrap();
    assert_eq!(
        seen["argv"],
        json!([
            "hook",
            "user-prompt-submit",
            "--state-directory",
            state.to_string_lossy()
        ])
    );
    assert_eq!(seen["runtime"], "codex");
    assert_eq!(seen["stdin"], stdin_payload);

    // 2. Fallback path under cmd.exe /d /c.
    let _ = fs::remove_file(&recorded);
    let out = run_cmd_raw(
        command,
        stdin_payload.as_bytes(),
        &[("PLUGIN_ROOT", None), ("CLAUDE_PLUGIN_ROOT", None)],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), block);
    let seen: Value = serde_json::from_str(&fs::read_to_string(&recorded).unwrap()).unwrap();
    assert_eq!(seen["argv"][3], state.to_string_lossy().as_ref());
    assert_eq!(seen["stdin"], stdin_payload);

    // 3. PLUGIN_ROOT overrides CLAUDE_PLUGIN_ROOT and fallback.
    let _ = fs::remove_file(&alt_recorded);
    let out = run_ps_restricted(
        command,
        stdin_payload.as_bytes(),
        &[
            ("PLUGIN_ROOT", Some(&alt_root)),
            ("CLAUDE_PLUGIN_ROOT", Some(&package)),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), block);
    assert_eq!(fs::read_to_string(&alt_recorded).unwrap(), "ALT_ROOT");

    // 4. CLAUDE_PLUGIN_ROOT overrides fallback when PLUGIN_ROOT is absent.
    let _ = fs::remove_file(&alt_recorded);
    let out = run_cmd_raw(
        command,
        stdin_payload.as_bytes(),
        &[
            ("PLUGIN_ROOT", None),
            ("CLAUDE_PLUGIN_ROOT", Some(&alt_root)),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), block);
    assert_eq!(fs::read_to_string(&alt_recorded).unwrap(), "ALT_ROOT");
}

#[test]
fn windows_hooks_stay_silent_on_missing_exe_nonzero_large_stderr_bad_utf8_and_case_mismatch() {
    let root = TempRoot::new("silent-errors");
    let home = root.0.join("home");
    let state = root.0.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let fake_exe = root.0.join("fake-hook");

    for runtime in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
        let package = install_integration_package(&home, runtime, &fake_exe, &state).unwrap();
        let prompt_hook = binary::hook_script(&package, "user-prompt-submit");
        let session_hook = binary::hook_script(&package, "session-start");
        let stop_hook = binary::hook_script(&package, "stop");
        let subagent_hook = binary::hook_script(&package, "subagent");

        // 1. Missing executable -> silent exit 0 for all 4 hooks.
        for hook in [&prompt_hook, &session_hook, &stop_hook, &subagent_hook] {
            let out = binary::hook_command(hook).output().unwrap();
            assert!(out.status.success(), "{hook:?}: {out:?}");
            assert!(out.stdout.is_empty(), "{hook:?}: {out:?}");
            assert!(out.stderr.is_empty(), "{hook:?}: {out:?}");
        }

        // 2. Non-zero exit with valid-looking stdout and >32KB stderr (must not deadlock or emit).
        executable::write_executable(
            &fake_exe,
            "#!/usr/bin/env python3\nimport sys\nsys.stderr.buffer.write(b'E' * 40000)\nsys.stdout.buffer.write(b'{\"decision\":\"block\",\"reason\":\"Collaboration message sent.\"}')\nsys.exit(7)\n",
        );
        for hook in [&prompt_hook, &session_hook, &stop_hook, &subagent_hook] {
            let out = binary::hook_command(hook).output().unwrap();
            assert!(out.status.success(), "{hook:?}: {out:?}");
            assert!(out.stdout.is_empty(), "{hook:?}: {out:?}");
            assert!(out.stderr.is_empty(), "{hook:?}: {out:?}");
        }

        // 3. Invalid UTF-8 bytes on stdout -> silent exit 0.
        executable::write_executable(
            &fake_exe,
            "#!/usr/bin/env python3\nimport sys\nsys.stdout.buffer.write(b'\\xff\\xfe\\xfd')\n",
        );
        for hook in [&prompt_hook, &session_hook] {
            let out = binary::hook_command(hook).output().unwrap();
            assert!(out.status.success(), "{hook:?}: {out:?}");
            assert!(out.stdout.is_empty(), "{hook:?}: {out:?}");
            assert!(out.stderr.is_empty(), "{hook:?}: {out:?}");
        }

        // 4. Case-mismatched output must be rejected (PowerShell default -eq is case-insensitive).
        executable::write_stdout_executable(
            &fake_exe,
            r#"{"decision":"BLOCK","reason":"Collaboration message sent."}"#,
        );
        let out = binary::hook_command(&prompt_hook).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "case mismatch leaked: {out:?}");

        executable::write_stdout_executable(
            &fake_exe,
            r#"{"systemMessage":"namedrop 9.0.0 is available (you have 1.0.0). Update: herdr plugin action invoke update-windows --plugin namedrop"}"#,
        );
        let out = binary::hook_command(&session_hook).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "case mismatch leaked: {out:?}");
    }
}

#[test]
fn windows_hooks_run_real_namedrop_binary_end_to_end_in_isolated_state() {
    let root = TempRoot::new("real-binary");
    let home = root.0.join("home");
    let state = root.0.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let namedrop_exe = Path::new(binary::namedrop_path());

    for runtime in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
        let package = install_integration_package(&home, runtime, namedrop_exe, &state).unwrap();
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(package.join("hooks/hooks.json")).unwrap())
                .unwrap();

        // Real `namedrop.exe hook stop` through installed stop.ps1 must stay silent and not create missing state.
        let missing_state = root.0.join("never-created-state");
        let missing_home = root.0.join(format!("home-missing-{}", runtime.as_str()));
        fs::create_dir_all(&missing_home).unwrap();
        let missing_pkg =
            install_integration_package(&missing_home, runtime, namedrop_exe, &missing_state)
                .unwrap();
        // `install_integration_package` writes its lease/permissions state; remove it
        // so we prove running `stop.ps1` does not recreate a missing state directory.
        if missing_state.exists() {
            fs::remove_dir_all(&missing_state).unwrap();
        }
        assert!(!missing_state.exists());
        let stop_payload = json!({
            "hook_event_name": "Stop",
            "session_id": "win-session",
            "prompt_id": "p1",
            "last_assistant_message": "done"
        })
        .to_string();
        let out = run_with_stdin(
            binary::hook_command(binary::hook_script(&missing_pkg, "stop")),
            stop_payload.as_bytes(),
        );
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert!(!missing_state.exists(), "stop hook created missing state");

        // Real `namedrop.exe hook user-prompt-submit` with a non-mention prompt through hooks.json command.
        let prompt_cmd = manifest["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let plain_prompt = json!({
            "hook_event_name": "UserPromptSubmit",
            "prompt": "Just checking the status.",
            "session_id": "win-session-1"
        })
        .to_string();
        let out = run_ps_restricted(
            prompt_cmd,
            plain_prompt.as_bytes(),
            &[("PLUGIN_ROOT", None), ("CLAUDE_PLUGIN_ROOT", None)],
        );
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");

        // Real `namedrop.exe hook subagent` through hooks.json command stays silent.
        let subagent_cmd = manifest["hooks"]["SubagentStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let subagent_payload = json!({
            "hook_event_name": "SubagentStart",
            "session_id": "win-session-1",
            "agent_id": "sub-1"
        })
        .to_string();
        let out = run_ps_restricted(
            subagent_cmd,
            subagent_payload.as_bytes(),
            &[("PLUGIN_ROOT", None), ("CLAUDE_PLUGIN_ROOT", None)],
        );
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        // Real `namedrop.exe hook session-start` emitting a real update notice
        // through `hooks/hooks.json` -> `scripts/session-start.ps1` -> `namedrop.exe`.
        let update_state = root.0.join(format!("update-state-{}", runtime.as_str()));
        let update_home = root.0.join(format!("update-home-{}", runtime.as_str()));
        fs::create_dir_all(&update_state).unwrap();
        fs::create_dir_all(&update_home).unwrap();
        fs::write(
            update_state.join("update-check.json"),
            json!({
                "schema_version": 1,
                "checked_at": 1,
                "remote_version": "99.0.0",
                "last_success_at": 1,
                "last_error": null
            })
            .to_string(),
        )
        .unwrap();
        let update_pkg =
            install_integration_package(&update_home, runtime, namedrop_exe, &update_state)
                .unwrap();
        let update_manifest: Value =
            serde_json::from_str(&fs::read_to_string(update_pkg.join("hooks/hooks.json")).unwrap())
                .unwrap();
        let session_cmd = update_manifest["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let session_payload = json!({
            "hook_event_name": "SessionStart",
            "source": "startup",
            "session_id": "win-update-session"
        })
        .to_string();
        let out = run_ps_restricted(
            session_cmd,
            session_payload.as_bytes(),
            &[
                ("HOME", Some(&update_home)),
                ("PLUGIN_ROOT", None),
                ("CLAUDE_PLUGIN_ROOT", None),
            ],
        );
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        let update = format!(
            "Namedrop 99.0.0 is available (you have {}). Update: herdr plugin action invoke update-windows --plugin namedrop",
            env!("CARGO_PKG_VERSION")
        );
        let expected_notice = match (runtime, namedrop::test_expected_server_notice()) {
            (AgentRuntime::Codex, Some(mut notice)) => {
                let banner = notice["systemMessage"].as_str().unwrap();
                notice["systemMessage"] = json!(format!("{banner}\n{update}"));
                notice
            }
            _ => json!({"systemMessage": update}),
        }
        .to_string();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            expected_notice,
            "{runtime:?}"
        );
    }
}
