use super::{HcMux, wire};
use crate::{SpaceId, mux::*};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

pub(super) trait Actions {
    fn core(&self, method: &str, params: Value) -> Result<Value, MuxError>;
    fn app(&self, command: &str, params: Value) -> Result<Value, MuxError>;
}

impl Actions for HcMux {
    fn core(&self, method: &str, params: Value) -> Result<Value, MuxError> {
        self.socket
            .call(method, params, Budget::ADAPTER_DEFAULT, None)
    }
    fn app(&self, command: &str, params: Value) -> Result<Value, MuxError> {
        app(&self.socket.path, command, params)
    }
}

fn app(socket: &Path, command: &str, params: Value) -> Result<Value, MuxError> {
    let home =
        std::env::var_os("HOME").ok_or_else(|| MuxError::Unavailable("HOME is missing".into()))?;
    let directory =
        crate::hc_ui::install::app_home_from(Path::new(&home), |name| std::env::var_os(name))
            .map_err(MuxError::Unavailable)?;
    // The CLI must address an existing window, never launch one on an action.
    std::os::unix::net::UnixStream::connect(directory.join("herdr-app.sock"))
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    let binary = crate::hc_ui::app_binary(|name| std::env::var_os(name))
        .ok_or_else(|| MuxError::Unavailable("Herdr app executable was not found".into()))?;
    let ready_until = Instant::now() + Duration::from_secs(2);
    loop {
        let binary = &binary;
        let mut process = Command::new(binary);
        process
            .env_clear()
            .env("HERDR_APP_HOME", &directory)
            .env("HC_SOCKET", socket)
            .env("HC_SESSION", "namedrop");
        for name in [
            "HOME",
            "PATH",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            "TMPDIR",
            "LANG",
            "USER",
            "HERDR_CORE_DIRS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                process.env(name, value);
            }
        }
        process.args(["do", command, &params.to_string()]);
        let output = crate::runtime::output_bounded(
            process,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            1024 * 1024,
        )
        .map_err(MuxError::Unavailable)?;
        if !output.status.success() {
            let refusal = serde_json::from_slice::<Value>(&output.stdout).ok();
            // The app learns new terminals asynchronously. Only an explicit refusal is safe to retry.
            if command == "terminal.peek"
                && refusal.as_ref().is_some_and(|r| r["error"].is_string())
                && Instant::now() < ready_until
            {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let detail = if output.stderr.is_empty() {
                &output.stdout
            } else {
                &output.stderr
            };
            return Err(MuxError::Unavailable(
                String::from_utf8_lossy(detail).trim().to_owned(),
            ));
        }
        return serde_json::from_slice(&output.stdout)
            .map_err(|e| MuxError::Protocol(e.to_string()));
    }
}

fn toast_text(text: &str, max_bytes: usize) -> String {
    let mut text: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    if text.len() > max_bytes {
        let mut end = max_bytes - '…'.len_utf8();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

fn labels(actions: &dyn Actions, pane: &PaneId, values: Value) -> Result<Applied, MuxError> {
    wire::local_terminal(pane.as_str())?;
    for (key, value) in values.as_object().expect("authored label map") {
        let value = value.as_str().expect("authored label value");
        if !key.starts_with("namedrop.")
            || key.len() == "namedrop.".len()
            || key.len() > 48
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
            || value.len() > 512
            || value.chars().any(char::is_control)
        {
            return Err(MuxError::Protocol("Invalid Namedrop terminal label".into()));
        }
    }
    actions.core(
        "terminal.label",
        json!({"terminal":pane.as_str(),"labels":values}),
    )?;
    Ok(Applied::Done)
}

pub(super) fn apply(mux: &HcMux, effect: &Effect) -> Result<Applied, MuxError> {
    apply_with(mux, effect, &mux.endpoint)
}

fn local_layout_id(id: &str) -> Result<(), MuxError> {
    if id.is_empty() || id.contains('/') {
        Err(MuxError::Unavailable(
            "Namedrop requires a local Herdr app space or tab".into(),
        ))
    } else {
        Ok(())
    }
}

fn apply_with(
    actions: &dyn Actions,
    effect: &Effect,
    endpoint: &Endpoint,
) -> Result<Applied, MuxError> {
    match effect {
        Effect::Identify { pane, alias, texts } => labels(
            actions,
            pane,
            json!({
                "namedrop.name":alias, "namedrop.ready":texts.ready, "namedrop.working":texts.working,
                "namedrop.attention":texts.attention, "namedrop.unknown":texts.unknown
            }),
        ),
        Effect::Badges { pane, badges } => {
            let mut awaiting = 0u64;
            let mut attention = 0u64;
            let mut relay = String::new();
            for badge in badges {
                match badge {
                    Badge::Awaiting(n) => awaiting = awaiting.saturating_add(*n),
                    Badge::Attention(n) => attention = attention.saturating_add(*n),
                    Badge::Relay { alias, summary } => relay = format!("{alias}: {summary}"),
                }
            }
            labels(
                actions,
                pane,
                json!({"namedrop.awaiting":if awaiting == 0 {String::new()} else {awaiting.to_string()},
                "namedrop.attention_count":if attention == 0 {String::new()} else {attention.to_string()}, "namedrop.relay":relay}),
            )
        }
        Effect::RenameTab { tab, label } => {
            local_layout_id(tab.as_str())?;
            actions.app("tab.rename", json!({"id":tab.as_str(),"name":label}))?;
            Ok(Applied::Done)
        }
        Effect::Notify {
            title,
            body,
            sound: _,
        } => {
            let title = toast_text(title, 160);
            let body = toast_text(body, 1024);
            let command = format!("namedrop.toast:{}", json!({"title":title,"body":body}));
            actions.app(&command, json!({}))?;
            Ok(Applied::Done)
        }
        Effect::OpenPopup(popup) => {
            let launcher =
                match crate::installed_runtime::directory().map_err(MuxError::Unavailable)? {
                    Some(runtime) => runtime.join("namedrop"),
                    None => crate::collaboration_executable()
                        .map_err(MuxError::Unavailable)?
                        .into(),
                };
            popup_with(actions, popup, endpoint, &launcher)
        }
        Effect::ReloadKeybindings => Ok(Applied::Unsupported),
    }
}

fn popup_with(
    actions: &dyn Actions,
    popup: &PopupSpec,
    endpoint: &Endpoint,
    launcher: &Path,
) -> Result<Applied, MuxError> {
    use std::os::unix::fs::PermissionsExt;
    if !launcher
        .metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    {
        return Err(MuxError::Unavailable(
            "Namedrop's launcher is missing or not executable".into(),
        ));
    }
    let target = &popup.target;
    wire::local_terminal(target.id.as_str())?;
    local_layout_id(target.tab.as_str())?;
    local_layout_id(target.space.as_str())?;
    if target.tab.as_str().is_empty() || target.space.as_str().is_empty() {
        return Err(MuxError::Unavailable(
            "Open Namedrop from a pane in a Herdr app tab".into(),
        ));
    }
    let mode = match popup.screen {
        PopupScreen::Name => "name",
        PopupScreen::Manage => "manage",
        PopupScreen::Doctor => "doctor",
        PopupScreen::Status => "status",
        PopupScreen::Tour => "tour",
    };
    let session = match target.agent.as_ref().map(|a| &a.session) {
        Some(SessionClaim::Reported(session)) => session.as_str(),
        _ => "",
    };
    actions.app("namedrop.ping", json!({}))?;
    let terminal = actions.core("terminal.run", json!({
        "argv":[launcher, "--endpoint", endpoint.key, "ui", "run", mode],
        "cwd":target.cwd, "no_parent":true, "rm":true,
        "labels":{"namedrop.popup":"true"}, "size":{"cols":80,"rows":24},
        "env":{"NAMEDROP_TARGET_WORKSPACE":target.space.as_str(), "NAMEDROP_TARGET_PANE":target.id.as_str(),
            "NAMEDROP_TARGET_TERMINAL":target.terminal.as_str(), "NAMEDROP_TARGET_SESSION":session,
            "NAMEDROP_STATE_DIR":popup.state_dir}
    }))?;
    let address = terminal["address"]
        .as_str()
        .ok_or_else(|| MuxError::Protocol("Herdr app returned no popup terminal".into()))?;
    wire::local_terminal(address)?;
    match actions.app("terminal.peek", json!({"terminal":address})) {
        Ok(reply) => Ok(Applied::Opened(reply)),
        Err(error) => {
            let _ = actions.core("terminal.kill", json!({"terminal":address}));
            Err(error)
        }
    }
}

fn new_pane(reply: &Value, cwd: &str) -> Result<NewPane, MuxError> {
    let id = reply["terminal"]
        .as_str()
        .ok_or_else(|| MuxError::Protocol("Herdr app returned no terminal".into()))?;
    wire::local_terminal(id)?;
    Ok(NewPane {
        id: PaneId::new(id),
        cwd: Some(cwd.into()),
    })
}
pub(super) fn open_space(mux: &impl Actions, cwd: &str, label: &str) -> Result<NewSpace, MuxError> {
    let reply = mux.app("space.new", json!({"name":label,"folder":cwd,"machine":""}))?;
    Ok(NewSpace {
        space: SpaceId::new(
            reply["space"]
                .as_str()
                .ok_or_else(|| MuxError::Protocol("Herdr app returned no space".into()))?,
        ),
        pane: new_pane(&reply, cwd)?,
    })
}
pub(super) fn open_tab(
    mux: &impl Actions,
    space: &SpaceId,
    cwd: &str,
    label: &str,
) -> Result<NewTab, MuxError> {
    local_layout_id(space.as_str())?;
    let reply = mux.app(
        "tab.new",
        json!({"space":space.as_str(),"name":label,"folder":cwd}),
    )?;
    Ok(NewTab {
        tab: TabId::new(
            reply["tab"]
                .as_str()
                .ok_or_else(|| MuxError::Protocol("Herdr app returned no tab".into()))?,
        ),
        pane: new_pane(&reply, cwd)?,
    })
}
pub(super) fn close(mux: &impl Actions, closing: &Closing) -> Result<(), MuxError> {
    let (command, id) = match closing {
        Closing::Space(id) => ("space.close", id.as_str()),
        Closing::Tab(id) => ("tab.close", id.as_str()),
    };
    local_layout_id(id)?;
    mux.app(command, json!({"id":id,"confirmed":true}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        replies: RefCell<VecDeque<Result<Value, MuxError>>>,
    }
    impl Fake {
        fn request(&self, method: &str, params: Value) -> Result<Value, MuxError> {
            assert!(params.get("caller").is_none());
            self.calls.borrow_mut().push((method.into(), params));
            self.replies
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(json!({})))
        }
    }
    impl Actions for Fake {
        fn core(&self, method: &str, params: Value) -> Result<Value, MuxError> {
            self.request(method, params)
        }
        fn app(&self, method: &str, params: Value) -> Result<Value, MuxError> {
            self.request(method, params)
        }
    }
    fn texts() -> StateTexts {
        StateTexts {
            ready: "ready".into(),
            working: "working".into(),
            attention: "needs you".into(),
            unknown: "unknown".into(),
        }
    }
    fn effect(fake: &Fake, effect: Effect) -> Result<Applied, MuxError> {
        apply_with(fake, &effect, &Endpoint::parse("hc:core"))
    }
    #[test]
    fn every_effect_arm_has_an_explicit_observable_mapping() {
        let fake = Fake::default();
        assert_eq!(
            effect(
                &fake,
                Effect::Identify {
                    pane: PaneId::new("t1"),
                    alias: "alpha".into(),
                    texts: texts()
                }
            )
            .unwrap(),
            Applied::Done
        );
        assert_eq!(
            fake.calls.borrow()[0],
            (
                "terminal.label".into(),
                json!({"terminal":"t1","labels":{
            "namedrop.name":"alpha","namedrop.ready":"ready","namedrop.working":"working","namedrop.attention":"needs you","namedrop.unknown":"unknown"}})
            )
        );
        effect(
            &fake,
            Effect::Badges {
                pane: PaneId::new("t1"),
                badges: vec![
                    Badge::Awaiting(2),
                    Badge::Attention(3),
                    Badge::Relay {
                        alias: "beta".into(),
                        summary: "reply".into(),
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[1].1["labels"],
            json!({"namedrop.awaiting":"2","namedrop.attention_count":"3","namedrop.relay":"beta: reply"})
        );
        effect(
            &fake,
            Effect::Badges {
                pane: PaneId::new("t1"),
                badges: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[2].1["labels"],
            json!({"namedrop.awaiting":"","namedrop.attention_count":"","namedrop.relay":""})
        );
        effect(
            &fake,
            Effect::RenameTab {
                tab: TabId::new("tb1"),
                label: "renamed".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[3],
            ("tab.rename".into(), json!({"id":"tb1","name":"renamed"}))
        );
        for sound in [false, true] {
            effect(
                &fake,
                Effect::Notify {
                    title: "reply".into(),
                    body: "from beta".into(),
                    sound,
                },
            )
            .unwrap();
            assert_eq!(
                fake.calls.borrow().last().unwrap(),
                &(
                    format!(
                        "namedrop.toast:{}",
                        json!({"title":"reply","body":"from beta"})
                    ),
                    json!({})
                )
            );
        }
        let count = fake.calls.borrow().len();
        assert_eq!(
            effect(&fake, Effect::ReloadKeybindings).unwrap(),
            Applied::Unsupported
        );
        assert_eq!(fake.calls.borrow().len(), count);
    }
    #[test]
    fn reply_toasts_flatten_controls_and_truncate_utf8_with_an_ellipsis() {
        let fake = Fake::default();
        for (body, expected) in [
            (
                "one\nsecond\r\tline\0".to_owned(),
                "one second  line ".to_owned(),
            ),
            ("é".repeat(600), format!("{}…", "é".repeat(510))),
            ("x".repeat(1024), "x".repeat(1024)),
        ] {
            effect(
                &fake,
                Effect::Notify {
                    title: "reply\nreceived".into(),
                    body,
                    sound: false,
                },
            )
            .unwrap();
            let calls = fake.calls.borrow();
            let command = &calls.last().unwrap().0;
            let notice: Value =
                serde_json::from_str(command.strip_prefix("namedrop.toast:").unwrap()).unwrap();
            assert_eq!(notice["title"], "reply received");
            assert_eq!(notice["body"], expected);
            assert!(notice["body"].as_str().unwrap().len() <= 1024);
        }
    }
    #[test]
    fn labels_are_bounded_and_checked_before_any_write() {
        let fake = Fake::default();
        for (key, value) in [
            ("Bad Key", "x".into()),
            ("herdr.space", "sp1".into()),
            ("namedrop.name", "x".repeat(513)),
            ("namedrop.name", "line\nbreak".into()),
        ] {
            let values = Value::Object([(key.into(), json!(value))].into_iter().collect());
            assert!(labels(&fake, &PaneId::new("t1"), values).is_err());
        }
        assert!(
            effect(
                &fake,
                Effect::Identify {
                    pane: PaneId::new("remote/t1"),
                    alias: "alpha".into(),
                    texts: texts()
                }
            )
            .is_err()
        );
        assert!(fake.calls.borrow().is_empty());
    }
    fn popup(screen: PopupScreen) -> PopupSpec {
        PopupSpec {
            screen,
            target: PaneFacts {
                id: PaneId::new("t1"),
                space: SpaceId::new("sp1"),
                tab: TabId::new("tb1"),
                terminal: TerminalId::new("t1"),
                agent: None,
                state: None,
                cwd: Some("/tmp".into()),
                title: None,
                idle_label: None,
                viewport_rows: None,
                reports_session: false,
            },
            state_dir: "/tmp/state with spaces".into(),
            socket: "hc:core".into(),
        }
    }
    #[test]
    fn all_popup_screens_launch_without_parent_or_caller_and_open_an_overlay() {
        for (screen, mode) in [
            (PopupScreen::Name, "name"),
            (PopupScreen::Manage, "manage"),
            (PopupScreen::Doctor, "doctor"),
            (PopupScreen::Status, "status"),
            (PopupScreen::Tour, "tour"),
        ] {
            let fake = Fake::default();
            fake.replies.borrow_mut().extend([
                Ok(json!({})),
                Ok(json!({"address":"t2"})),
                Ok(json!({"overlay":"peek"})),
            ]);
            assert_eq!(
                popup_with(
                    &fake,
                    &popup(screen),
                    &Endpoint::parse("hc:core"),
                    Path::new("/bin/sh")
                )
                .unwrap(),
                Applied::Opened(json!({"overlay":"peek"}))
            );
            let calls = fake.calls.borrow();
            assert_eq!(calls[0], ("namedrop.ping".into(), json!({})));
            assert_eq!(calls[1].0, "terminal.run");
            assert_eq!(calls[1].1["rm"], true);
            assert_eq!(calls[1].1["labels"], json!({"namedrop.popup":"true"}));
            assert_eq!(calls[1].1["no_parent"], true);
            assert_eq!(calls[1].1["size"], json!({"cols":80,"rows":24}));
            assert!(calls[1].1.get("parent").is_none());
            assert_eq!(
                calls[1].1["argv"],
                json!(["/bin/sh", "--endpoint", "hc:core", "ui", "run", mode])
            );
            assert_eq!(
                calls[1].1["env"],
                json!({"NAMEDROP_TARGET_WORKSPACE":"sp1","NAMEDROP_TARGET_PANE":"t1","NAMEDROP_TARGET_TERMINAL":"t1","NAMEDROP_TARGET_SESSION":"","NAMEDROP_STATE_DIR":"/tmp/state with spaces"})
            );
            assert_eq!(calls[2], ("terminal.peek".into(), json!({"terminal":"t2"})));
        }
    }
    #[test]
    fn popup_requires_its_lifetime_owner_before_starting_a_terminal() {
        let fake = Fake::default();
        fake.replies
            .borrow_mut()
            .push_back(Err(MuxError::Unavailable("mod not loaded".into())));
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name),
                &Endpoint::parse("hc:core"),
                Path::new("/bin/sh")
            )
            .is_err()
        );
        assert_eq!(
            *fake.calls.borrow(),
            vec![("namedrop.ping".into(), json!({}))]
        );
    }

    #[test]
    fn failed_overlay_kills_its_helper_and_invalid_targets_start_nothing() {
        let fake = Fake::default();
        fake.replies.borrow_mut().extend([
            Ok(json!({})),
            Ok(json!({"address":"t2"})),
            Err(MuxError::Unavailable("closed window".into())),
        ]);
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name),
                &Endpoint::parse("hc:core"),
                Path::new("/bin/sh")
            )
            .is_err()
        );
        assert_eq!(
            fake.calls.borrow()[3],
            ("terminal.kill".into(), json!({"terminal":"t2"}))
        );
        let fake = Fake::default();
        let mut spec = popup(PopupScreen::Name);
        spec.target.tab = TabId::new("");
        assert!(
            popup_with(
                &fake,
                &spec,
                &Endpoint::parse("hc:core"),
                Path::new("/bin/sh")
            )
            .is_err()
        );
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name),
                &Endpoint::parse("hc:core"),
                Path::new("/missing")
            )
            .is_err()
        );
        assert!(fake.calls.borrow().is_empty());
    }
    #[test]
    fn creation_replies_follow_recorded_app_shape_and_closes_are_explicit() {
        let fake = Fake::default();
        let records = include_str!("fixtures/app.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        for (command, reply_key) in [("space.new", "space"), ("tab.new", "tab")] {
            let record = records.iter().find(|r| {
                r["dir"] == "note" && r["msg"]["note"] == format!("herdr-app do {command}")
            });
            let reply = record.expect("recorded app command")["msg"]["reply"].clone();
            assert!(reply[reply_key].is_string());
            fake.replies.borrow_mut().push_back(Ok(reply));
        }
        let space = open_space(&fake, "/tmp", "new").unwrap();
        let tab = open_tab(&fake, &space.space, "/tmp", "second").unwrap();
        close(&fake, &Closing::Tab(tab.tab)).unwrap();
        close(&fake, &Closing::Space(space.space)).unwrap();
        assert_eq!(fake.calls.borrow()[2].0, "tab.close");
        assert_eq!(fake.calls.borrow()[3].0, "space.close");
        assert_eq!(fake.calls.borrow()[2].1["confirmed"], true);
    }
    #[test]
    fn remote_layout_actions_are_refused_before_any_app_call() {
        let fake = Fake::default();
        assert!(
            effect(
                &fake,
                Effect::RenameTab {
                    tab: TabId::new("remote/tb1"),
                    label: "x".into()
                }
            )
            .is_err()
        );
        assert!(open_tab(&fake, &SpaceId::new("remote/sp1"), "/tmp", "x").is_err());
        assert!(close(&fake, &Closing::Space(SpaceId::new("remote/sp1"))).is_err());
        assert!(fake.calls.borrow().is_empty());
    }
    #[test]
    fn popup_effect_dispatches_to_the_overlay_handler() {
        let fake = Fake::default();
        fake.replies.borrow_mut().extend([
            Ok(json!({})),
            Ok(json!({"address":"t2"})),
            Ok(json!({"overlay":"peek"})),
        ]);
        assert_eq!(
            effect(
                &fake,
                Effect::OpenPopup(Box::new(popup(PopupScreen::Doctor)))
            )
            .unwrap(),
            Applied::Opened(json!({"overlay":"peek"}))
        );
        assert_eq!(fake.calls.borrow()[1].1["no_parent"], true);
        assert_eq!(fake.calls.borrow()[2].0, "terminal.peek");
    }
}
