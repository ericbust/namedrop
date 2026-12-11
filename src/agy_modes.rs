use crate::{AgentRuntime, DiscoveredPane, integration::pane_agent_runtime, mux::MuxRead};
use std::path::Path;

pub(crate) const SUMMARY: &str =
    "Antigravity runs hooks outside this pane, so Namedrop cannot connect its session.";
pub(crate) const EXPLANATION: &str = "Antigravity remote-control, --remote-agent, --sandbox, acp and the shared server run hooks outside the pane. Namedrop cannot bind that session to this pane, so mentions to it stay queued. Sending another prompt or installing the hooks again does not help.";
pub(crate) const UNKNOWN: &str = "Namedrop could not read or identify the Antigravity mode from its process arguments and environment. Its mode is unknown, so Namedrop cannot confirm that hooks run in this pane. AGY_ENABLE_SHARED_SERVER alone does not prove whether a session uses the server.";
pub(crate) const FIX: &str = "Restart agy in this pane without remote-control, --remote-agent, --sandbox or acp, and without AGY_ENABLE_SHARED_SERVER. Start it directly in the pane instead of using agy server.";
pub(crate) const ROSTER: &str = "unavailable; Antigravity hooks run outside the pane or its mode is unknown; see namedrop doctor";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Local,
    OutsidePane,
    Unknown,
}

fn is_agy(program: &str) -> bool {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "agy" | "antigravity" | "antigravity-cli"))
}

fn agy_arguments(argv: &[String]) -> Option<&[String]> {
    let program = argv.first()?;
    let index = if is_agy(program) {
        0
    } else if Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| matches!(s, "node" | "bun"))
        && argv.get(1).is_some_and(|s| is_agy(s))
    {
        1
    } else {
        return None;
    };
    Some(&argv[index + 1..])
}

fn parse(argv: Option<&[String]>, environment: Option<&[String]>) -> Mode {
    let Some(args) = argv.and_then(agy_arguments) else {
        return Mode::Unknown;
    };
    let args = &args[..args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len())];
    if args
        .iter()
        .any(|arg| matches!(arg.split('=').next(), Some("--remote-agent" | "--sandbox")))
        || args
            .first()
            .is_some_and(|arg| matches!(arg.as_str(), "remote-control" | "acp"))
    {
        return Mode::OutsidePane;
    }
    let Some(environment) = environment else {
        return Mode::Unknown;
    };
    let shared_enabled = environment
        .iter()
        .any(|entry| entry == "AGY_ENABLE_SHARED_SERVER=1");
    if args.first().is_some_and(|arg| arg == "server") && shared_enabled {
        Mode::OutsidePane
    } else if shared_enabled
        || args
            .iter()
            .skip(1)
            .any(|arg| matches!(arg.as_str(), "remote-control" | "acp" | "server"))
    {
        Mode::Unknown
    } else {
        Mode::Local
    }
}

fn process_mode(pid: u32) -> Mode {
    let argv = crate::terminal::process_arguments(pid);
    let environment = crate::terminal::process_environment(pid);
    parse(argv.as_deref(), environment.as_deref())
}

pub(crate) fn pane_mode(mux: &impl MuxRead, pane: &DiscoveredPane) -> Mode {
    if pane_agent_runtime(pane) != Some(AgentRuntime::Antigravity) {
        return Mode::Local;
    }
    let Some(pids) = crate::terminal::foreground_process_ids(mux, &pane.pane_id) else {
        return Mode::Unknown;
    };
    let mut mode = Mode::Unknown;
    let mut unreadable = false;
    for pid in pids {
        let Some(argv) = crate::terminal::process_arguments(pid) else {
            unreadable = true;
            continue;
        };
        if agy_arguments(&argv).is_none() {
            continue;
        }
        let observed = process_mode(pid);
        if observed == Mode::OutsidePane {
            return observed;
        }
        unreadable |= observed == Mode::Unknown;
        mode = observed;
    }
    if unreadable { Mode::Unknown } else { mode }
}

pub(crate) fn hook_mode(ancestors: &[u32]) -> Mode {
    let mut unreadable = false;
    for &pid in ancestors {
        let Some(argv) = crate::terminal::process_arguments(pid) else {
            unreadable = true;
            continue;
        };
        if agy_arguments(&argv).is_some() {
            let mode = process_mode(pid);
            return if unreadable && mode == Mode::Local {
                Mode::Unknown
            } else {
                mode
            };
        }
    }
    Mode::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_and_environment_modes() {
        for (argv, env, expected) in [
            (Some(vec!["agy"]), Some(vec![]), Mode::Local),
            (
                Some(vec!["/opt/bin/agy", "remote-control"]),
                None,
                Mode::OutsidePane,
            ),
            (Some(vec!["agy", "acp"]), Some(vec![]), Mode::OutsidePane),
            (
                Some(vec!["agy", "--remote-agent"]),
                Some(vec![]),
                Mode::OutsidePane,
            ),
            (
                Some(vec!["agy", "--sandbox=true"]),
                Some(vec![]),
                Mode::OutsidePane,
            ),
            (
                Some(vec!["agy", "--sandbox"]),
                Some(vec![]),
                Mode::OutsidePane,
            ),
            (
                Some(vec!["agy", "server"]),
                Some(vec!["AGY_ENABLE_SHARED_SERVER=1"]),
                Mode::OutsidePane,
            ),
            (
                Some(vec!["agy", "server"]),
                Some(vec!["AGY_ENABLE_SHARED_SERVER=0"]),
                Mode::Local,
            ),
            (
                Some(vec!["agy"]),
                Some(vec!["AGY_ENABLE_SHARED_SERVER=1"]),
                Mode::Unknown,
            ),
            (Some(vec!["agy", "server"]), None, Mode::Unknown),
            (Some(vec!["agy"]), None, Mode::Unknown),
            (None, Some(vec![]), Mode::Unknown),
            (Some(vec![]), Some(vec![]), Mode::Unknown),
            (
                Some(vec!["agy", "help", "server"]),
                Some(vec!["AGY_ENABLE_SHARED_SERVER=1"]),
                Mode::Unknown,
            ),
            (
                Some(vec!["agy", "--", "--sandbox"]),
                Some(vec![]),
                Mode::Local,
            ),
            (
                Some(vec!["agy", "-p", "remote-control"]),
                Some(vec![]),
                Mode::Unknown,
            ),
            (Some(vec!["sh", "agy", "acp"]), Some(vec![]), Mode::Unknown),
            (
                Some(vec!["node", "/opt/agy", "acp"]),
                Some(vec![]),
                Mode::OutsidePane,
            ),
            (
                Some(vec!["agy", "server"]),
                Some(vec!["OTHER_AGY_ENABLE_SHARED_SERVER=1"]),
                Mode::Local,
            ),
        ] {
            let argv = argv.map(|v| v.into_iter().map(str::to_owned).collect::<Vec<_>>());
            let env = env.map(|v| v.into_iter().map(str::to_owned).collect::<Vec<_>>());
            assert_eq!(
                parse(argv.as_deref(), env.as_deref()),
                expected,
                "{argv:?} {env:?}"
            );
        }
    }
}

#[cfg(test)]
#[path = "../tests/support/agy_modes.rs"]
pub(crate) mod fixture;

#[cfg(test)]
mod process_tests {
    use super::*;

    #[test]
    fn reads_own_process_arguments_environment_and_hook_ancestor_mode() {
        let root = std::env::temp_dir().join(format!("nd-agy-modes-{}", std::process::id()));
        for (args, enabled, expected) in [
            (vec!["server"], true, Mode::OutsidePane),
            (vec!["server"], false, Mode::Local),
            (vec!["remote-control"], false, Mode::OutsidePane),
            (vec![], false, Mode::Local),
        ] {
            let process = fixture::process(&root, &args, enabled, fixture_command);
            assert_eq!(process_mode(process.pid()), expected);
            assert_eq!(hook_mode(&[process.pid()]), expected);
        }
        assert_eq!(hook_mode(&[u32::MAX]), Mode::Unknown);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
pub(crate) fn fixture_command(program: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.env_clear();
    command
}
