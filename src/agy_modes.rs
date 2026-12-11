use crate::{AgentRuntime, DiscoveredPane, integration::pane_agent_runtime, mux::MuxRead};
use std::path::Path;

pub(crate) const SUMMARY: &str =
    "Antigravity runs hooks outside this pane, so Namedrop cannot connect its session.";
pub(crate) const EXPLANATION: &str = "Antigravity remote-control, --remote-agent, acp and server run hooks outside the pane. Namedrop cannot bind that session to this pane, so mentions to it stay queued. Sending another prompt or installing the hooks again does not help.";
pub(crate) const SHARED_SERVER: &str = "AGY_ENABLE_SHARED_SERVER=1 is set. If this agy attaches to a shared server, its hooks may not reach this pane.";
pub(crate) const FIX: &str = "Restart agy in this pane without remote-control, --remote-agent or acp. Start it directly in the pane instead of using agy server.";
pub(crate) const ROSTER: &str =
    "unavailable; Antigravity hooks run outside the pane; see namedrop doctor";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Local,
    OutsidePane,
    SharedServerVariable,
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
        .first()
        .is_some_and(|arg| matches!(arg.as_str(), "remote-control" | "acp" | "server"))
    {
        return Mode::OutsidePane;
    }
    let mut remote_agent = false;
    for arg in args {
        let flag = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'));
        let Some(flag) = flag else { break };
        let (name, value) = flag.split_once('=').map_or((flag, "true"), |pair| pair);
        if !matches!(name, "remote-agent" | "sandbox") {
            continue;
        }
        let enabled = match value {
            "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
            "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
            _ => return Mode::Unknown,
        };
        if name == "remote-agent" {
            remote_agent = enabled;
        }
    }
    if remote_agent {
        return Mode::OutsidePane;
    }
    let Some(environment) = environment else {
        return Mode::Unknown;
    };
    let shared_enabled = environment
        .iter()
        .any(|entry| entry == "AGY_ENABLE_SHARED_SERVER=1");
    if args
        .iter()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "remote-control" | "acp" | "server"))
    {
        Mode::Unknown
    } else if shared_enabled {
        Mode::SharedServerVariable
    } else {
        Mode::Local
    }
}

pub(crate) fn modes<'a>(
    mux: &impl MuxRead,
    panes: &'a [DiscoveredPane],
) -> std::collections::BTreeMap<&'a str, Mode> {
    panes
        .iter()
        .filter(|pane| pane_agent_runtime(pane) == Some(AgentRuntime::Antigravity))
        .map(|pane| (pane.pane_id.as_str(), pane_mode(mux, pane)))
        .collect()
}

pub(crate) fn pane_mode(mux: &impl MuxRead, pane: &DiscoveredPane) -> Mode {
    if pane_agent_runtime(pane) != Some(AgentRuntime::Antigravity) {
        return Mode::Local;
    }
    let Ok(process) = mux.process(&crate::mux::PaneId::new(&pane.pane_id)) else {
        return Mode::Unknown;
    };
    foreground_mode(
        process.foreground_group,
        &process.foreground_pids,
        crate::terminal::process_argv_environment,
        |pid| crate::terminal::ancestor_pids(pid).collect(),
    )
}

fn foreground_mode(
    leader: Option<u32>,
    pids: &[u32],
    read: impl Fn(u32) -> Option<(Vec<String>, Option<Vec<String>>)>,
    ancestors: impl Fn(u32) -> Vec<u32>,
) -> Mode {
    let mut observed = Vec::new();
    for pid in leader
        .into_iter()
        .chain(pids.iter().copied().filter(|pid| Some(*pid) != leader))
    {
        let Some((argv, environment)) = read(pid) else {
            continue;
        };
        if agy_arguments(&argv).is_none() {
            continue;
        }
        let mode = parse(Some(&argv), environment.as_deref());
        if Some(pid) == leader {
            return mode;
        }
        observed.push((pid, mode));
    }
    let outer = observed
        .iter()
        .filter(|(pid, _)| {
            let parents = ancestors(*pid);
            !observed.iter().any(|(other, _)| parents.contains(other))
        })
        .map(|(_, mode)| *mode)
        .collect::<Vec<_>>();
    if outer.contains(&Mode::Local) {
        Mode::Local
    } else {
        outer.first().copied().unwrap_or(Mode::Unknown)
    }
}

pub(crate) fn hook_mode(ancestors: &[u32]) -> Mode {
    for &pid in ancestors {
        let Some((argv, environment)) = crate::terminal::process_argv_environment(pid) else {
            continue;
        };
        if agy_arguments(&argv).is_some() {
            return parse(Some(&argv), environment.as_deref());
        }
    }
    Mode::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(args: &[&str], env: Option<&[&str]>) -> Mode {
        let argv = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let env = env.map(|entries| entries.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        parse(Some(&argv), env.as_deref())
    }

    #[test]
    fn argv_and_environment_modes() {
        for (argv, env, expected) in [
            (vec!["agy"], Some(vec![]), Mode::Local),
            (vec!["agy", "--sandbox"], Some(vec![]), Mode::Local),
            (vec!["agy", "--sandbox=true"], Some(vec![]), Mode::Local),
            (
                vec!["agy"],
                Some(vec!["AGY_ENABLE_SHARED_SERVER=1"]),
                Mode::SharedServerVariable,
            ),
            (vec!["agy"], None, Mode::Unknown),
            (vec![], Some(vec![]), Mode::Unknown),
            (vec!["sh", "agy", "acp"], Some(vec![]), Mode::Unknown),
            (vec!["node", "/opt/agy", "acp"], None, Mode::OutsidePane),
            (
                vec!["agy", "--", "--remote-agent"],
                Some(vec![]),
                Mode::Local,
            ),
            (
                vec!["agy", "-p", "remote-control"],
                Some(vec![]),
                Mode::Unknown,
            ),
        ] {
            assert_eq!(
                classify(&argv, env.as_deref()),
                expected,
                "{argv:?} {env:?}"
            );
        }
        for (argv, expected) in [
            (
                vec!["agy", "--remote-agent=true", "-remote-agent=False"],
                Mode::Local,
            ),
            (
                vec!["agy", "-remote-agent=0", "--remote-agent=T"],
                Mode::OutsidePane,
            ),
            (vec!["agy", "-remote-agent", "false"], Mode::OutsidePane),
            (vec!["agy", "prompt", "--remote-agent"], Mode::Local),
        ] {
            assert_eq!(classify(&argv, Some(&[])), expected, "{argv:?}");
        }
        assert_eq!(parse(None, None), Mode::Unknown);
        for command in ["remote-control", "acp", "server"] {
            for env in [None, Some(vec![]), Some(vec!["AGY_ENABLE_SHARED_SERVER=1"])] {
                for action in ["start", "status", "stop", "restart", "run"] {
                    assert_eq!(
                        classify(&["agy", command, action], env.as_deref()),
                        Mode::OutsidePane
                    );
                }
            }
        }
    }

    #[test]
    fn go_remote_agent_boolean_flags() {
        for prefix in ["-", "--"] {
            assert_eq!(
                classify(&["agy", &format!("{prefix}remote-agent")], Some(&[])),
                Mode::OutsidePane
            );
            for (values, expected) in [
                (
                    &["1", "t", "T", "TRUE", "true", "True"][..],
                    Mode::OutsidePane,
                ),
                (&["0", "f", "F", "FALSE", "false", "False"][..], Mode::Local),
                (&["", "yes", "Truee", "2", "truE"][..], Mode::Unknown),
            ] {
                for value in values {
                    let flag = format!("{prefix}remote-agent={value}");
                    assert_eq!(classify(&["agy", &flag], Some(&[])), expected, "{flag}");
                    let sandbox = format!("{prefix}sandbox={value}");
                    let sandbox_mode = if expected == Mode::Unknown {
                        Mode::Unknown
                    } else {
                        Mode::Local
                    };
                    assert_eq!(
                        classify(&["agy", &sandbox], Some(&[])),
                        sandbox_mode,
                        "{sandbox}"
                    );
                }
            }
        }
    }

    #[test]
    fn foreground_prefers_pane_agy_and_ignores_unreadable_members() {
        let read = |pid| match pid {
            10 => Some((vec!["agy".into()], Some(vec![]))),
            20 => Some((
                vec!["agy".into(), "remote-control".into(), "status".into()],
                Some(vec![]),
            )),
            30 => Some((
                vec!["agy".into(), "-p".into(), "remote-control".into()],
                Some(vec![]),
            )),
            _ => None,
        };
        for nested in [20, 30] {
            for pids in [vec![99, nested, 10], vec![10, nested, 99]] {
                assert_eq!(
                    foreground_mode(Some(10), &pids, read, |_| vec![]),
                    Mode::Local
                );
                assert_eq!(
                    foreground_mode(None, &pids, read, |pid| if pid == nested {
                        vec![10]
                    } else {
                        vec![]
                    }),
                    Mode::Local
                );
            }
        }
        assert_eq!(
            foreground_mode(None, &[99, 10], read, |_| vec![]),
            Mode::Local
        );
        assert_eq!(
            foreground_mode(None, &[99], read, |_| vec![]),
            Mode::Unknown
        );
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
            (vec!["server"], false, Mode::OutsidePane),
            (vec!["remote-control"], false, Mode::OutsidePane),
            (vec![], false, Mode::Local),
        ] {
            let process = fixture::process(&root, &args, enabled, fixture_command);
            let (argv, env) = crate::terminal::process_argv_environment(process.pid()).unwrap();
            assert_eq!(parse(Some(&argv), env.as_deref()), expected);
            assert_eq!(hook_mode(&[process.pid()]), expected);
        }
        assert_eq!(hook_mode(&[u32::MAX]), Mode::Unknown);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
pub(crate) fn fixture_command(program: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.env_clear().env("NAMEDROP_FIXTURE", "1");
    command
}
