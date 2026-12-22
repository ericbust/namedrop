#![cfg(unix)] // Exercises the Unix-only Herdr app adapter.
#[path = "support/binary.rs"]
mod binary;
#[path = "support/executable.rs"]
mod executable;

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// The retired 1.14 pre-release panel manifest: removal recognizes it by this shape.
const LEGACY_PANEL_MANIFEST: &str = r#"{"place":"none","title":"Namedrop","palette":[{"title":"Namedrop: Open panel","command":"mod.open","args":{"name":"namedrop"}}]}"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nd-hc-install-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for directory in [
            "home",
            "app",
            "state/runtime/current",
            "state/runtime/herdr-app/namedrop",
        ] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let runtime = root.join("state/runtime");
        symlink(binary::namedrop_path(), runtime.join("current/namedrop")).unwrap();
        executable::write_executable(
            runtime.join("namedrop"),
            "#!/bin/sh\nexec \"${0%/*}/current/namedrop\" \"$@\"\n",
        );
        fs::set_permissions(runtime.join("namedrop"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(runtime.join("owner"), "standalone\n").unwrap();
        let source =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("integrations/herdr-app/launcher");
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            fs::copy(
                entry.path(),
                runtime.join("herdr-app/namedrop").join(entry.file_name()),
            )
            .unwrap();
        }
        fs::write(root.join("app/keys.json"), json!({"global":{"alt-shift-i":"person.action","ctrl-k":"keep"},"terminal":{"ctrl-c":"copy"}}).to_string()).unwrap();
        Self(root)
    }

    fn command(&self, remove: bool) -> Command {
        self.command_at(remove, None)
    }

    fn command_at(&self, remove: bool, state: Option<&Path>) -> Command {
        let mut command = binary::namedrop();
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.join("home"))
            .env("HERDR_APP_HOME", self.0.join("app"))
            .env("NAMEDROP_STATE_DIR", self.0.join("state"))
            .env("HERDR_PLUGIN_STATE_DIR", self.0.join("must-not-use-herdr"));
        if let Some(state) = state {
            command.arg("--plugin-state").arg(state);
        }
        command
            .args(["hc", "install", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if remove {
            command.arg("--remove");
        }
        command
    }

    fn run(&self, remove: bool) -> Value {
        let output = bounded(
            self.command(remove)
                .args(["--input-json", "{\"confirmed\":true}"])
                .spawn()
                .unwrap(),
        );
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["status"], "ok", "{report}");
        assert_eq!(
            report["operation"],
            if remove {
                "hc.install.remove"
            } else {
                "hc.install"
            }
        );
        report["data"].clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bounded(child: Child) -> Output {
    bounded_for(child, Duration::from_secs(10))
}

fn bounded_for(mut child: Child, timeout: Duration) -> Output {
    let deadline = Instant::now() + timeout;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            panic!(
                "hc install did not finish: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn hc_profile_account_directory_installs_codex_package_without_following_a_directory_link() {
    let f = Fixture::new();
    let account = f.0.join("home/.config/agent-accounts/codex-personal");
    let old_codex = f.0.join("codex");
    fs::create_dir_all(account.parent().unwrap()).unwrap();
    fs::create_dir(&old_codex).unwrap();
    symlink(&old_codex, &account).unwrap();
    let install = || {
        bounded(
            f.command(false)
                .env("CODEX_HOME", &account)
                .env("CLAUDE_CONFIG_DIR", f.0.join("claude"))
                .args(["--input-json", "{\"confirmed\":true}"])
                .spawn()
                .unwrap(),
        )
    };
    let rejected = install();
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(
        String::from_utf8_lossy(&rejected.stdout).contains("is not a regular directory"),
        "{rejected:?}"
    );
    fs::remove_file(&account).unwrap();
    fs::create_dir(&account).unwrap();
    let installed = install();
    assert!(installed.status.success(), "{installed:?}");
    assert!(account.join("rules/namedrop.rules").is_file());
    assert!(account.join("config.toml").is_file());
    assert!(f.0.join("home/.agents/skills/namedrop/SKILL.md").is_file());
    assert!(!fs::symlink_metadata(&account).unwrap().is_symlink());
    assert_eq!(
        fs::read_to_string(f.0.join("home/.config/namedrop/state-directory"))
            .unwrap()
            .trim(),
        f.0.join("state").to_str().unwrap()
    );
}

#[test]
fn hc_install_twice_and_remove_preserve_personal_keys_and_rex() {
    let f = Fixture::new();
    let rex = [
        (
            "home/.config/namedrop/rex.json",
            "{\"state\":\"/scratch/rex\",\"keep\":true}\n",
        ),
        ("home/.config/rex/init.lua", "require('namedrop').setup()\n"),
        ("home/.config/rex/namedrop.lua", "return { keep = true }\n"),
        ("rex-state/runtime/owner", "standalone\n"),
        ("rex-state/runtime/namedrop", "Rex launcher\n"),
    ];
    for (path, contents) in rex {
        let path = f.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let first = f.run(false);
    assert_eq!(first["state_directory"], json!(f.0.join("state")));
    assert!(
        first["keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key["key"] == "alt-shift-i" && key["status"] == "shadowed")
    );
    let keys = fs::read(f.0.join("app/keys.json")).unwrap();
    let config = fs::read(f.0.join("app/mods/namedrop-name/config.json")).unwrap();
    let package = fs::read(f.0.join("home/.agents/skills/namedrop/SKILL.md")).unwrap();
    f.run(false);
    assert_eq!(fs::read(f.0.join("app/keys.json")).unwrap(), keys);
    assert_eq!(
        fs::read(f.0.join("app/mods/namedrop-name/config.json")).unwrap(),
        config
    );
    assert_eq!(
        fs::read(f.0.join("home/.agents/skills/namedrop/SKILL.md")).unwrap(),
        package
    );
    for remove in [false, true] {
        let output = bounded(f.command(remove).spawn().unwrap());
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("requires"),
            "{output:?}"
        );
        assert!(!f.0.join("state/runtime/retired.json").exists());
    }
    let removed = f.run(true);
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["packages_removed"], true);
    assert!(!f.0.join("app/mods/namedrop-name").exists());
    let keys: Value =
        serde_json::from_slice(&fs::read(f.0.join("app/keys.json")).unwrap()).unwrap();
    assert_eq!(
        keys,
        json!({"global":{"alt-shift-i":"person.action","ctrl-k":"keep"},"terminal":{"ctrl-c":"copy"}})
    );
    assert!(!f.0.join("home/.agents/skills/namedrop/SKILL.md").exists());
    assert_eq!(f.run(true)["removed"], false);
    let refused = bounded(
        f.command(false)
            .args(["--input-json", "{\"confirmed\":true}"])
            .spawn()
            .unwrap(),
    );
    assert_eq!(refused.status.code(), Some(69));
    assert!(refused.stdout.is_empty());
    for (path, contents) in rex {
        assert_eq!(fs::read_to_string(f.0.join(path)).unwrap(), contents);
    }
    assert!(!f.0.join("must-not-use-herdr").exists());
}

#[test]
fn hc_remove_waits_for_the_exclusive_gate_and_removes_unshared_packages() {
    let f = Fixture::new();
    f.run(false);
    let gate = fs::File::open(f.0.join("state/runtime/commands.lock")).unwrap();
    gate.lock_shared().unwrap();
    let mut child = f
        .command(true)
        .args(["--input-json", "{\"confirmed\":true}"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(child.try_wait().unwrap().is_none());
    assert!(!f.0.join("state/runtime/retired.json").exists());
    drop(gate);
    let output = bounded(child);
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["operation"], "hc.install.remove");
    assert_eq!(report["data"]["packages_removed"], true);
    assert!(!f.0.join("home/.agents/skills/namedrop").exists());
    assert!(f.0.join("state/runtime/namedrop").exists());
}

#[test]
fn hc_install_uses_standalone_state_selection_and_refuses_handoff() {
    for explicit in [false, true] {
        let f = Fixture::new();
        let state = f.0.join("state");
        let record = f.0.join("home/.config/namedrop/state-directory");
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        fs::write(&record, format!("{}\n", state.display())).unwrap();
        let mut command = f.command_at(false, explicit.then_some(state.as_path()));
        command.env_remove("NAMEDROP_STATE_DIR");
        if explicit {
            fs::write(&record, "/must-not-use-record\n").unwrap();
        }
        let output = bounded(
            command
                .args(["--input-json", "{\"confirmed\":true}"])
                .spawn()
                .unwrap(),
        );
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["data"]["state_directory"], json!(state));
        let marker = json!({"reason":"herdr_handoff","successor":f.0.join("successor"),"at":"now"});
        fs::write(state.join("runtime/retired.json"), marker.to_string()).unwrap();
        for remove in [false, true] {
            let output = bounded(
                f.command(remove)
                    .args(["--input-json", "{\"confirmed\":true}"])
                    .spawn()
                    .unwrap(),
            );
            assert_eq!(output.status.code(), Some(69), "{output:?}");
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("ND-INSTALL-001"));
            assert!(f.0.join("app/mods/namedrop-name").exists());
        }
    }
}

#[test]
fn same_state_hosts_survive_each_others_removal_and_rex_shell_repair() {
    let output = bounded_for(
        binary::command("python3")
            .args([
                "-I",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/hc_coexist.py"),
                binary::namedrop_path(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
        Duration::from_secs(90),
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn failed_first_install_restores_keys_packages_and_membership_then_retries() {
    let f = Fixture::new();
    let conflict = f.0.join("home/.claude/skills/namedrop");
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("SKILL.md"), "personal skill\n").unwrap();
    let keys = fs::read(f.0.join("app/keys.json")).unwrap();
    let output = bounded(
        f.command(false)
            .args(["--input-json", "{\"confirmed\":true}"])
            .spawn()
            .unwrap(),
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(f.0.join("app/keys.json")).unwrap(), keys);
    assert_eq!(
        fs::read_to_string(conflict.join("SKILL.md")).unwrap(),
        "personal skill\n"
    );
    for path in [
        "home/.config/namedrop/hc.json",
        "app/mods/namedrop-name",
        "home/.agents/skills/namedrop",
        "home/.local/bin/namedrop",
        "state/codex-sandbox.json",
    ] {
        assert!(!f.0.join(path).exists(), "left {path}");
    }
    fs::remove_dir_all(conflict).unwrap();
    f.run(false);
    assert_eq!(f.run(true)["removed"], true);
    assert!(f.0.join("state/runtime/retired.json").exists());
}

#[test]
fn hc_removal_accepts_an_alias_of_the_recorded_state() {
    let f = Fixture::new();
    f.run(false);
    let alias = f.0.join("alias");
    symlink(f.0.join("state"), &alias).unwrap();
    let record_path = f.0.join("home/.config/namedrop/hc.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["state"] = json!(alias);
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let output = bounded(
        f.command(true)
            .args(["--input-json", "{\"confirmed\":true}"])
            .spawn()
            .unwrap(),
    );
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["data"]["removed"], true);
    assert!(!f.0.join("home/.config/namedrop/hc.json").exists());
    assert!(f.0.join("state/runtime/retired.json").exists());
}

#[test]
fn first_hc_install_skips_unsafe_claude_settings_with_the_existing_notice() {
    for shape in [
        "file outside",
        "directory outside",
        "dangling file",
        "dangling directory",
        "link to directory",
        "directory",
    ] {
        let f = Fixture::new();
        let claude = f.0.join("home/account");
        let outside = f.0.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("settings.json"), "{}\n").unwrap();
        match shape {
            "directory outside" => symlink(&outside, &claude).unwrap(),
            "dangling directory" => symlink(f.0.join("home/missing"), &claude).unwrap(),
            _ => fs::create_dir(&claude).unwrap(),
        }
        let settings = claude.join("settings.json");
        match shape {
            "file outside" => symlink(outside.join("settings.json"), &settings).unwrap(),
            "dangling file" => symlink(f.0.join("home/missing.json"), &settings).unwrap(),
            "link to directory" => symlink(&outside, &settings).unwrap(),
            "directory" => fs::create_dir(&settings).unwrap(),
            _ => {}
        }
        let link = if shape.contains("directory")
            && shape != "link to directory"
            && shape != "directory"
        {
            &claude
        } else {
            &settings
        };
        let original_link = fs::read_link(link).ok();
        let output = bounded(
            f.command(false)
                .env("CLAUDE_CONFIG_DIR", &claude)
                .args(["--input-json", "{\"confirmed\":true}"])
                .spawn()
                .unwrap(),
        );
        assert!(output.status.success(), "{shape}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Namedrop skipped Claude Code permissions:"),
            "{shape}: {stderr}"
        );
        assert!(
            stderr.contains("Claude agents will be prompted until settings are fixed"),
            "{shape}: {stderr}"
        );
        assert_eq!(fs::read_link(link).ok(), original_link, "{shape}");
        assert_eq!(
            fs::read_to_string(outside.join("settings.json")).unwrap(),
            "{}\n"
        );
        assert!(!f.0.join("home/missing.json").exists());
        assert!(!f.0.join("home/missing").exists());
        if shape == "directory" {
            assert_eq!(fs::read_dir(settings).unwrap().count(), 0);
        }
        assert!(f.0.join("home/.config/namedrop/hc.json").is_file());
        assert!(f.0.join("app/mods/namedrop-name/main.js").is_file());
        assert!(!f.0.join("state/claude-permissions.json").exists());
    }
}

#[test]
fn repair_replaces_the_owned_panel_with_launchers_and_migrates_only_owned_keys() {
    let f = Fixture::new();
    f.run(false);
    let app = f.0.join("app");
    let record_path = f.0.join("home/.config/namedrop/hc.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    for module in record["modules"].as_array().unwrap() {
        fs::remove_dir_all(module.as_str().unwrap()).unwrap();
    }
    record.as_object_mut().unwrap().remove("modules");
    record["module"] = json!(app.join("mods/namedrop"));
    record["inserted_keys"] = json!({"alt-shift-i":"namedrop.name","alt-shift-m":"namedrop.manage","alt-shift-s":"namedrop.status"});
    fs::write(&record_path, record.to_string()).unwrap();
    let panel = app.join("mods/namedrop");
    fs::create_dir_all(&panel).unwrap();
    for name in [
        "main.js",
        "model.js",
        "mod.json",
        "keys.json",
        "config.json",
    ] {
        let text = if name == "mod.json" {
            LEGACY_PANEL_MANIFEST
        } else {
            "old panel"
        };
        fs::write(panel.join(name), text).unwrap();
    }
    fs::write(panel.join("personal.txt"), "keep").unwrap();
    fs::write(
        app.join("keys.json"),
        json!({"global":{"alt-shift-i":"namedrop.name","alt-shift-s":"person.changed"}})
            .to_string(),
    )
    .unwrap();
    fs::create_dir_all(app.join("layouts")).unwrap();
    fs::write(app.join("layouts/main.json"), "personal layout").unwrap();
    let result = f.run(false);
    assert_eq!(result["modules"].as_array().unwrap().len(), 11);
    assert!(!panel.join("main.js").exists());
    assert_eq!(
        fs::read_to_string(panel.join("personal.txt")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(app.join("layouts/main.json")).unwrap(),
        "personal layout"
    );
    for module in result["modules"].as_array().unwrap() {
        let module = Path::new(module.as_str().unwrap());
        let manifest: Value =
            serde_json::from_slice(&fs::read(module.join("mod.json")).unwrap()).unwrap();
        if module.ends_with("namedrop-popup") {
            assert_eq!(
                manifest,
                json!({"place":"none","overlay":{"width":1,"height":1}})
            );
            continue;
        }
        assert_eq!(manifest["palette"].as_array().unwrap().len(), 1);
        assert_eq!(manifest["palette"][0]["command"], "mod.open");
        assert_eq!(
            manifest["palette"][0]["args"]["name"],
            module.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(manifest["overlay"], json!({"width":1,"height":1}));
    }
    let keys: Value = serde_json::from_slice(&fs::read(app.join("keys.json")).unwrap()).unwrap();
    assert_eq!(
        keys["global"]["alt-shift-i"],
        json!({"command":"mod.open","args":{"name":"namedrop-name"}})
    );
    assert!(keys["global"].get("alt-shift-m").is_none());
    assert_eq!(keys["global"]["alt-shift-s"], "person.changed");
    f.run(false);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(app.join("keys.json")).unwrap()).unwrap(),
        keys
    );
}

#[test]
fn remove_accepts_the_owned_legacy_panel_without_touching_layouts() {
    let f = Fixture::new();
    f.run(false);
    let app = f.0.join("app");
    let record_path = f.0.join("home/.config/namedrop/hc.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    for module in record["modules"].as_array().unwrap() {
        fs::remove_dir_all(module.as_str().unwrap()).unwrap();
    }
    record.as_object_mut().unwrap().remove("modules");
    let panel = app.join("mods/namedrop");
    record["module"] = json!(panel);
    record["inserted_keys"] = json!({"alt-shift-i":"namedrop.name"});
    fs::write(&record_path, record.to_string()).unwrap();
    fs::create_dir_all(&panel).unwrap();
    fs::write(panel.join("main.js"), "old panel").unwrap();
    fs::write(panel.join("mod.json"), LEGACY_PANEL_MANIFEST).unwrap();
    fs::write(
        app.join("keys.json"),
        json!({"global":{"alt-shift-i":"namedrop.name","ctrl-k":"person.keep"}}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(app.join("layouts")).unwrap();
    fs::write(app.join("layouts/main.json"), "personal layout").unwrap();
    assert_eq!(f.run(true)["removed"], true);
    assert!(!panel.exists());
    assert_eq!(
        fs::read_to_string(app.join("layouts/main.json")).unwrap(),
        "personal layout"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(app.join("keys.json")).unwrap()).unwrap(),
        json!({"global":{"ctrl-k":"person.keep"}})
    );
    assert!(!record_path.exists());
}

#[test]
fn popup_module_is_owned_repaired_and_removed_with_personal_files_preserved() {
    let f = Fixture::new();
    let first = f.run(false);
    let popup = f.0.join("app/mods/namedrop-popup");
    assert!(first["modules"].as_array().unwrap().contains(&json!(popup)));
    let config: Value =
        serde_json::from_slice(&fs::read(popup.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        config,
        json!({"request":f.0.join("state/hc/popup-request.json")})
    );
    for name in ["main.js", "mod.json", "config.json"] {
        let expected = fs::read(popup.join(name)).unwrap();
        fs::write(popup.join(name), "stale").unwrap();
        f.run(false);
        assert_eq!(fs::read(popup.join(name)).unwrap(), expected);
    }
    fs::write(popup.join("personal.txt"), "keep").unwrap();
    f.run(true);
    assert!(!popup.join("main.js").exists());
    assert!(!popup.join("mod.json").exists());
    assert!(!popup.join("config.json").exists());
    assert_eq!(
        fs::read_to_string(popup.join("personal.txt")).unwrap(),
        "keep"
    );
}

#[test]
fn repair_upgrades_action_only_installation_with_popup_module() {
    let f = Fixture::new();
    f.run(false);
    let popup = f.0.join("app/mods/namedrop-popup");
    fs::remove_dir_all(&popup).unwrap();
    let record_path = f.0.join("home/.config/namedrop/hc.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["modules"]
        .as_array_mut()
        .unwrap()
        .retain(|module| module != &json!(popup));
    assert_eq!(record["modules"].as_array().unwrap().len(), 10);
    fs::write(record_path, record.to_string()).unwrap();
    let keys = fs::read(f.0.join("app/keys.json")).unwrap();
    let repaired = f.run(false);
    assert_eq!(repaired["modules"].as_array().unwrap().len(), 11);
    assert!(popup.join("main.js").is_file());
    assert!(popup.join("mod.json").is_file());
    assert!(popup.join("config.json").is_file());
    assert_eq!(fs::read(f.0.join("app/keys.json")).unwrap(), keys);
}

#[test]
fn unowned_popup_is_preserved_on_fresh_install_upgrade_and_removal() {
    for upgrade in [false, true] {
        let f = Fixture::new();
        let popup = f.0.join("app/mods/namedrop-popup");
        if upgrade {
            f.run(false);
            fs::remove_dir_all(&popup).unwrap();
            let record_path = f.0.join("home/.config/namedrop/hc.json");
            let mut record: Value =
                serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
            record["modules"]
                .as_array_mut()
                .unwrap()
                .retain(|module| module != &json!(popup));
            fs::write(record_path, record.to_string()).unwrap();
        }
        fs::create_dir_all(&popup).unwrap();
        fs::write(popup.join("main.js"), "personal popup").unwrap();
        let output = bounded(
            f.command(false)
                .args(["--input-json", "{\"confirmed\":true}"])
                .spawn()
                .unwrap(),
        );
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("not managed by Namedrop"),
            "{output:?}"
        );
        assert_eq!(
            fs::read_to_string(popup.join("main.js")).unwrap(),
            "personal popup"
        );
        f.run(true);
        assert_eq!(
            fs::read_to_string(popup.join("main.js")).unwrap(),
            "personal popup"
        );
    }
}

#[test]
fn repair_adopts_only_exact_unrecorded_popup_files() {
    for changed in [
        None,
        Some("main.js"),
        Some("mod.json"),
        Some("config.json"),
        Some("personal.txt"),
    ] {
        let f = Fixture::new();
        f.run(false);
        let popup = f.0.join("app/mods/namedrop-popup");
        let record_path = f.0.join("home/.config/namedrop/hc.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        record["modules"]
            .as_array_mut()
            .unwrap()
            .retain(|module| module != &json!(popup));
        fs::write(&record_path, record.to_string()).unwrap();
        if let Some(name) = changed {
            fs::write(popup.join(name), "personal contents").unwrap();
        }
        let before: Vec<_> = fs::read_dir(&popup)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (path.clone(), fs::read(path).unwrap())
            })
            .collect();
        if changed.is_none() {
            let repaired = f.run(false);
            assert!(
                repaired["modules"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(popup))
            );
            let record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
            assert!(
                record["modules"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(popup))
            );
            for (path, bytes) in &before {
                assert_eq!(fs::read(path).unwrap(), *bytes);
            }
            f.run(true);
            assert!(!popup.exists());
        } else {
            let output = bounded(
                f.command(false)
                    .args(["--input-json", "{\"confirmed\":true}"])
                    .spawn()
                    .unwrap(),
            );
            assert!(!output.status.success(), "{changed:?}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("not managed by Namedrop"),
                "{output:?}"
            );
            f.run(true);
            for (path, bytes) in before {
                assert_eq!(fs::read(path).unwrap(), bytes);
            }
        }
    }
}

#[test]
fn fresh_install_adopts_exact_popup_left_after_rollback() {
    let f = Fixture::new();
    f.run(false);
    let popup = f.0.join("app/mods/namedrop-popup");
    let files: Vec<_> = ["main.js", "mod.json", "config.json"]
        .into_iter()
        .map(|name| (name, fs::read(popup.join(name)).unwrap()))
        .collect();
    fs::remove_file(f.0.join("home/.config/namedrop/hc.json")).unwrap();
    for entry in fs::read_dir(f.0.join("app/mods")).unwrap() {
        let path = entry.unwrap().path();
        if path != popup {
            fs::remove_dir_all(path).unwrap();
        }
    }
    let installed = f.run(false);
    assert!(
        installed["modules"]
            .as_array()
            .unwrap()
            .contains(&json!(popup))
    );
    for (name, bytes) in files {
        assert_eq!(fs::read(popup.join(name)).unwrap(), bytes);
    }
    f.run(true);
    assert!(!popup.exists());
}
