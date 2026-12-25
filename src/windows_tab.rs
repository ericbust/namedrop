//! Herdr launches a tab with a fresh terminal PATH. Start from the packaged
//! executable and keep the result visible even when setup or update fails.
use namedrop::{
    daemon,
    mux::home::{self, Home, Inherited},
};
use std::{
    env,
    io::{self, IsTerminal},
    path::PathBuf,
    process::{Command, ExitCode, Stdio},
};

pub(super) fn run(inherited: &dyn Inherited) -> ExitCode {
    let result = match perform(inherited) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    };
    if io::stdin().is_terminal() {
        eprintln!("\nPress Enter when you are done reading.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    result
}

fn perform(inherited: &dyn Inherited) -> Result<(), Box<dyn std::error::Error>> {
    let exe = env::current_exe()?;
    let root = exe
        .parent()
        .and_then(|p| p.parent())
        .ok_or("Missing installation directory")?;
    let host = home::resolve(&home::Flags::default(), inherited)?;
    let message = "Open this tab inside a Herdr workspace.";
    let Home::Herdr = host else {
        return Err(message.into());
    };
    let location = host.location(inherited).ok_or(message)?;
    let endpoint = location.endpoint.ok_or(message)?;
    let workspace = location.space.ok_or(message)?;
    if workspace.as_str().is_empty() || endpoint.key.is_empty() || !io::stdin().is_terminal() {
        return Err(message.into());
    }
    match env::args().nth(2).as_deref() {
        Some("setup") => {
            println!("Namedrop setup");
            let mut command = daemon::command(
                &exe,
                daemon::Scope::Space(&endpoint, &workspace),
                daemon::Starter::Caller,
            );
            if let Some(pane) = location.pane {
                command.args(["--herdr-pane", pane.as_str()]);
            }
            let output = command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .args([
                    "--json",
                    "activate",
                    "--input-json",
                    r#"{"confirmed":true}"#,
                ])
                .output()?;
            if !output.status.success() {
                return Err(format!(
                    "Activation failed. {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )
                .into());
            }
            let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            let data = &report["data"];
            if data["space_id"] != workspace.as_str() || data["activated"] != true {
                return Err("Activation did not confirm this workspace.".into());
            }
            let packages = data["integration_packages"]
                .as_object()
                .filter(|p| !p.is_empty())
                .ok_or("Activation returned no integration report.")?;
            let mut complete = true;
            for (name, package) in packages {
                let installed = package["installed"] == true;
                complete &= installed;
                println!(
                    "  {name}  {}",
                    if installed {
                        "installed"
                    } else {
                        "needs attention"
                    }
                );
            }
            if !complete {
                return Err(
                    "Review integration conflicts in Namedrop Doctor and retry setup.".into(),
                );
            }
            println!("Setup complete. Start fresh agent sessions and verify a request and reply.");
        }
        Some("update") => {
            println!("Update Namedrop");
            if !root.join(".namedrop-install.json").is_file() {
                return Err("This directory is a source checkout. Update and rebuild the checkout separately.".into());
            }
            let python = PathBuf::from(
                env::var_os("NAMEDROP_TAB_PYTHON")
                    .ok_or("Open Update Namedrop from the workspace menu.")?,
            );
            if !python.is_absolute() || !python.is_file() {
                return Err("The plugin's Python interpreter is unavailable.".into());
            }
            println!("Check for a compatible release? [y/N]");
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                println!("Update cancelled.");
                return Ok(());
            }
            let status = Command::new(python)
                .args(["-I", "-B"])
                .arg(root.join("scripts/update_windows.py"))
                .arg("--dest")
                .arg(root)
                .status()?;
            if !status.success() {
                return Err("Update did not complete.".into());
            }
        }
        _ => return Err("Unknown Namedrop tab.".into()),
    }
    Ok(())
}
