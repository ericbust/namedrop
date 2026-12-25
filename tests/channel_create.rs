#[path = "support/binary.rs"]
mod binary;
#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/delivered.rs"]
mod delivered;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/xws.rs"]
mod xws;

use namedrop::{StateNamespace, dashboard::snapshot::SpaceKey};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};
use xws::Fixture;

const UNREACHABLE: &str = "Herdr isn't reachable. Check that Herdr is running, then try again.";

/// A Herdr that keeps its workspaces and panes in a JSON file, so creating
/// and closing them is observable, and logs every call it gets.
const FAKE_HERDR: &str = r#"#!/usr/bin/python3
import json, os, sys
args = sys.argv[1:]
root = os.path.dirname(os.path.abspath(__file__))
path = os.path.join(root, 'herdr-state.json')
with open(os.path.join(root, 'herdr-calls.jsonl'), 'a') as log:
    log.write(json.dumps({'args': args, 'socket': os.environ.get('HERDR_SOCKET_PATH')}) + '\n')
with open(path) as source:
    state = json.load(source)
def save():
    with open(path + '.next', 'w') as out:
        json.dump(state, out)
    os.replace(path + '.next', path)
def failing(flag):
    return os.path.exists(os.path.join(root, 'fail-' + flag))
def option(name):
    return args[args.index(name) + 1]
def opened(cwd):
    # Herdr opens in the home folder when it can't use the one it was given.
    return os.path.join(root, 'home') if failing('ignore-cwd') else cwd
def new_pane(workspace, tab, cwd):
    pane = {'pane_id': workspace + ':p%d' % state['next'], 'tab_id': tab, 'workspace_id': workspace,
            'terminal_id': 'term-%d' % state['next'], 'cwd': cwd, 'agent': None, 'agent_status': 'unknown'}
    state['panes'].append(pane)
    return pane
if args == ['workspace', 'list']:
    going = os.path.join(root, 'vanish-on-list')
    if os.path.exists(going):
        with open(going) as named:
            os.rmdir(named.read())
        os.remove(going)
    if failing('workspace-list'):
        sys.stderr.write('{"error":{"code":"server_not_running"}}')
        sys.exit(1)
    rows = []
    for number, workspace in enumerate(state['workspaces']):
        row = {'workspace_id': workspace['id'], 'label': workspace['label'], 'number': number + 1}
        if workspace.get('checkout'):
            row['worktree'] = {'checkout_path': workspace['checkout']}
        rows.append(row)
    print(json.dumps({'result': {'type': 'workspace_list', 'workspaces': rows}}))
elif args[:2] == ['workspace', 'create']:
    state['next'] += 1
    workspace = 'w%d' % state['next']
    state['workspaces'].append({'id': workspace, 'label': option('--label')})
    pane = new_pane(workspace, workspace + ':t1', opened(option('--cwd')))
    save()
    print(json.dumps({'result': {'type': 'workspace_created',
        'workspace': {'workspace_id': workspace, 'label': option('--label')},
        'tab': {'tab_id': workspace + ':t1'}, 'root_pane': pane}}))
elif args[:2] == ['tab', 'create']:
    if failing('tab-create'):
        sys.stderr.write('tab create failed')
        sys.exit(1)
    state['next'] += 1
    workspace = option('--workspace')
    tab = workspace + ':t%d' % state['next']
    pane = new_pane(workspace, tab, opened(option('--cwd')))
    save()
    print(json.dumps({'result': {'type': 'tab_created', 'tab': {'tab_id': tab}, 'root_pane': pane}}))
elif args[:2] == ['workspace', 'close']:
    state['workspaces'] = [w for w in state['workspaces'] if w['id'] != args[2]]
    state['panes'] = [p for p in state['panes'] if p['workspace_id'] != args[2]]
    save()
    print('{}')
elif args[:2] == ['tab', 'close']:
    state['panes'] = [p for p in state['panes'] if p['tab_id'] != args[2]]
    save()
    print('{}')
elif args[:2] == ['pane', 'list']:
    panes = state['panes']
    if '--workspace' in args:
        panes = [p for p in panes if p['workspace_id'] == option('--workspace')]
    print(json.dumps({'result': {'panes': panes}}))
elif args[:2] == ['worktree', 'list']:
    if failing('worktree-list'):
        sys.stderr.write('worktree list failed')
        sys.exit(1)
    workspace = [w for w in state['workspaces'] if w['id'] == args[3]]
    if workspace and workspace[0].get('checkout'):
        print(json.dumps({'result': {'worktrees': [{'path': workspace[0]['checkout'], 'open_workspace_id': args[3]}]}}))
    else:
        sys.stderr.write('{"error":{"code":"not_git_worktree"}}')
        sys.exit(1)
elif args[:2] == ['pane', 'report-metadata']:
    if failing('report-metadata'):
        sys.stderr.write('report-metadata failed')
        sys.exit(1)
    print('{}')
elif args[:2] == ['pane', 'process-info']:
    print(json.dumps({'result': {'process_info': {'shell_pid': 42, 'foreground_process_group_id': 42, 'foreground_processes': []}}}))
else:
    print('{}')
"#;

struct Server {
    child: Child,
    state: PathBuf,
    port: u16,
    cookie: String,
    csrf: String,
}

struct Response {
    status: u16,
    body: String,
}

impl Response {
    fn error(&self) -> String {
        serde_json::from_str::<Value>(&self.body).unwrap_or_else(|_| panic!("{}", self.body))
            ["error"]
            .as_str()
            .unwrap_or_else(|| panic!("{}", self.body))
            .to_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("{}", self.body))
    }
}

/// The Herdr this test runs: w1 is a plain folder with two agents, w2 is
/// paused, w3 is deactivated and sits on a checkout.
fn herdr_state(f: &Fixture) -> Value {
    let pane = |workspace: &str, pane: &str, tab: &str, cwd: &Path| {
        json!({"pane_id": pane, "tab_id": tab, "workspace_id": workspace,
               "terminal_id": format!("term-{pane}"), "cwd": cwd, "agent": "codex",
               "agent_status": "idle", "agent_session": {"value": xws::session(pane)}})
    };
    let repo = f.root.join("repo");
    let checkout = f.root.join("checkout");
    fs::create_dir_all(&checkout).unwrap();
    json!({
        "next": 3,
        "workspaces": [
            {"id": "w1", "label": "ws1"},
            {"id": "w2", "label": "ws2"},
            {"id": "w3", "label": "ws3", "checkout": checkout},
        ],
        "panes": [
            pane("w1", "pane-1-lead", "w1:t1", &repo),
            pane("w1", "pane-1-planner", "w1:t2", &repo),
            pane("w2", "pane-2-lead", "w2:t1", &repo),
            pane("w3", "pane-3-lead", "w3:t1", &f.root.join("elsewhere")),
        ],
    })
}

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::create_dir_all(f.root.join("home/project")).unwrap();
    fs::write(f.root.join("home/notes.txt"), "").unwrap();
    f.sql(
        "UPDATE worktrees SET paused = 1 WHERE worktree_id = 'w2';
           UPDATE worktrees SET deactivated = 1 WHERE worktree_id = 'w3';",
    );
    write_state(&f, &herdr_state(&f));
    f
}

fn write_state(f: &Fixture, state: &Value) {
    let next = f.root.join("herdr-state.json.test");
    fs::write(&next, state.to_string()).unwrap();
    fs::rename(next, f.root.join("herdr-state.json")).unwrap();
}

fn read_state(f: &Fixture) -> Value {
    serde_json::from_str(&fs::read_to_string(f.root.join("herdr-state.json")).unwrap()).unwrap()
}

fn calls(f: &Fixture) -> Vec<Vec<String>> {
    fs::read_to_string(f.root.join("herdr-calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let call: Value = serde_json::from_str(line).unwrap();
            assert_eq!(call["socket"], "socket-a", "{line}");
            serde_json::from_value(call["args"].clone()).unwrap()
        })
        .collect()
}

fn creations(f: &Fixture) -> Vec<Vec<String>> {
    calls(f)
        .into_iter()
        .filter(|args| {
            matches!(
                args.iter().map(String::as_str).take(2).collect::<Vec<_>>()[..],
                ["workspace" | "tab", "create" | "close"] | ["pane", "run"]
            )
        })
        .collect()
}

fn fail(f: &Fixture, what: &str, failing: bool) {
    let flag = f.root.join(format!("fail-{what}"));
    if failing {
        fs::write(flag, "").unwrap();
    } else {
        let _ = fs::remove_file(flag);
    }
}

fn key(workspace: &str) -> String {
    SpaceKey::of(&StateNamespace::for_space("socket-a", workspace))
        .as_str()
        .to_owned()
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

impl Server {
    fn start(f: &Fixture) -> Self {
        let shim = f.root.join("fake-herdr");
        executable::write_executable(&shim, FAKE_HERDR);
        let home = f.root.join("home");
        let stderr = fs::File::create(f.root.join("dashboard.stderr")).unwrap();
        let child = crate::binary::namedrop()
            .arg("--plugin-state")
            .arg(&f.state)
            .arg("dashboard-server")
            .env("HERDR_BIN_PATH", &shim)
            .env("TMPDIR", &f.root)
            .env("HOME", &home)
            .env("SHELL", "/bin/sh")
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("HERDR_CONFIG_PATH", home.join("herdr.toml"))
            .env("CODEX_HOME", home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("NAMEDROP_CHANNEL_ROUTER", "off")
            .env_remove("ZDOTDIR")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_PLUGIN_STATE_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let info = loop {
            if let Ok(bytes) = fs::read(f.state.join("dashboard/server.json"))
                && let Ok(info) = serde_json::from_slice::<Value>(&bytes)
                && info["pid"] == child.id()
            {
                break info;
            }
            assert!(Instant::now() < deadline, "dashboard did not start");
            thread::sleep(Duration::from_millis(20));
        };
        let port = info["port"].as_u64().unwrap() as u16;
        let session = fs::read_to_string(f.state.join("dashboard/session")).unwrap();
        let mut server = Self {
            child,
            state: f.state.clone(),
            port,
            cookie: format!("namedrop_dashboard_{port}={session}"),
            csrf: String::new(),
        };
        let response = server.request("GET", "/api/session", &[("Cookie", &server.cookie)], "");
        assert_eq!(response.status, 200, "{}", response.body);
        server.csrf = response.json()["csrf_token"].as_str().unwrap().to_owned();
        server
    }

    fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Response {
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            request.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
        }
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        if method == "POST" {
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        request.push_str(body);
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        Response {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            body: body.to_owned(),
        }
    }

    fn post_with(&self, path: &str, body: &Value, extra: &[(&str, &str)]) -> Response {
        let mut headers = vec![
            ("Cookie", self.cookie.as_str()),
            ("X-Namedrop-Csrf", self.csrf.as_str()),
            ("Content-Type", "application/json"),
        ];
        headers.extend_from_slice(extra);
        self.request("POST", path, &headers, &body.to_string())
    }

    fn create_channel(&self, workspace: &str, name: &str, folder: &str) -> Response {
        self.post_with(
            &format!("/w/{}/channels", key(workspace)),
            &json!({"name": name, "folder": folder}),
            &[],
        )
    }

    fn add_agent(&self, workspace: &str, body: Value) -> Response {
        self.post_with(&format!("/w/{}/agents", key(workspace)), &body, &[])
    }

    fn channel_folder(&self, workspace: &str) -> Response {
        self.request(
            "GET",
            &format!("/w/{}/folder", key(workspace)),
            &[("Cookie", &self.cookie)],
            "",
        )
    }

    fn folders(&self, workspace: &str) -> Response {
        self.request(
            "GET",
            &format!("/w/{}/folders", key(workspace)),
            &[("Cookie", &self.cookie)],
            "",
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        xws::stop_workers(&self.state);
    }
}

#[test]
fn every_new_channel_and_agent_request_needs_the_session_csrf_and_same_origin() {
    let f = fixture();
    let server = Server::start(&f);
    let channel = json!({"name": "Proto", "folder": "~/project"});
    let agent = json!({"kind": "claude", "name": "coder", "persona": null});
    let origin = format!("http://127.0.0.1:{}", server.port);
    for (path, body) in [
        (format!("/w/{}/channels", key("w1")), &channel),
        (format!("/w/{}/agents", key("w1")), &agent),
    ] {
        let body = body.to_string();
        let json_type = ("Content-Type", "application/json");
        let cookie = ("Cookie", server.cookie.as_str());
        let csrf = ("X-Namedrop-Csrf", server.csrf.as_str());
        for (headers, status) in [
            (vec![json_type, csrf], 401),
            (vec![json_type, cookie], 403),
            (
                vec![
                    json_type,
                    cookie,
                    ("X-Namedrop-Csrf", "0".repeat(64).leak()),
                ],
                403,
            ),
            (
                vec![json_type, cookie, csrf, ("Origin", "https://evil.example")],
                403,
            ),
            (
                vec![json_type, cookie, csrf, ("Sec-Fetch-Site", "cross-site")],
                403,
            ),
            (
                vec![json_type, cookie, csrf, ("Sec-Fetch-Site", "same-site")],
                403,
            ),
            (vec![json_type, cookie, csrf, ("Host", "evil.example")], 403),
            (vec![json_type, cookie, csrf, ("Host", "localhost:1")], 403),
        ] {
            assert_eq!(
                server.request("POST", &path, &headers, &body).status,
                status,
                "{path} {headers:?}"
            );
        }
        let unknown = path.replacen(&key("w1"), &key("w9"), 1);
        let response = server.post_with(&unknown, &serde_json::from_str(&body).unwrap(), &[]);
        assert_eq!(response.status, 404, "{}", response.body);
        assert_eq!(
            response.error(),
            "Namedrop doesn't know this channel. Reload the page, then try again."
        );
        let same_origin = server.post_with(
            &unknown,
            &serde_json::from_str(&body).unwrap(),
            &[("Origin", &origin), ("Sec-Fetch-Site", "same-origin")],
        );
        assert_eq!(same_origin.status, 404, "the page's own headers pass");
    }
    assert_eq!(creations(&f), Vec::<Vec<String>>::new());
    let folders = format!("/w/{}/folders", key("w1"));
    assert_eq!(server.request("GET", &folders, &[], "").status, 401);
    for header in [
        ("Origin", "https://evil.example"),
        ("Sec-Fetch-Site", "same-site"),
    ] {
        assert_eq!(
            server
                .request("GET", &folders, &[("Cookie", &server.cookie), header], "")
                .status,
            403
        );
    }
    assert_eq!(
        server
            .request(
                "GET",
                &folders,
                &[
                    ("Cookie", &server.cookie),
                    ("Sec-Fetch-Site", "same-origin")
                ],
                ""
            )
            .status,
        200
    );
    assert_eq!(server.folders("w9").status, 404);
}

/// Namedrop opens no Rex session or tab yet, so a Rex session refuses each
/// form at once, in Rex's words, and nothing is created or typed anywhere.
#[test]
fn a_rex_session_refuses_new_channels_and_agents_before_reaching_a_multiplexer() {
    let f = fixture();
    let socket = "rex:/nonexistent-namedrop-rex.sock";
    f.sql(&format!(
        "INSERT INTO worktrees (session_socket_id, worktree_id, activated, paused, deactivated, created_at_ms)
         VALUES ('{socket}', 'session:s1', 1, 0, 0, 0);"
    ));
    let server = Server::start(&f);
    let key = SpaceKey::of(&StateNamespace::for_space(socket, "session:s1"))
        .as_str()
        .to_owned();
    let get = |path: &str| server.request("GET", path, &[("Cookie", &server.cookie)], "");
    let channel = "Channels can't create a channel in Rex yet. Start a Rex session, activate Namedrop in it, and it shows here as a channel.";
    let agent = "Channels can't add an agent in Rex yet. Start the agent in a Rex pane, then name it there.";
    for (what, response, sentence) in [
        (
            "new channel",
            server.post_with(
                &format!("/w/{key}/channels"),
                &json!({"name": "Proto", "folder": f.root.join("home/project")}),
                &[],
            ),
            channel,
        ),
        ("recent folders", get(&format!("/w/{key}/folders")), channel),
        (
            "add agent",
            server.post_with(
                &format!("/w/{key}/agents"),
                &json!({"kind": "claude", "name": "coder"}),
                &[],
            ),
            agent,
        ),
        ("agent folder", get(&format!("/w/{key}/folder")), agent),
    ] {
        assert_eq!(response.status, 501, "{what}: {}", response.body);
        assert_eq!(response.error(), sentence, "{what}");
    }
    assert_eq!(creations(&f), Vec::<Vec<String>>::new());
}

#[test]
fn recent_folders_list_each_workspace_folder_newest_first_and_need_herdr() {
    let f = fixture();
    let server = Server::start(&f);
    let response = server.folders("w1");
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        response.json(),
        json!({"folders": [f.root.join("checkout"), f.root.join("repo")]}),
        "w3's checkout wins over its pane, and w2 shares w1's folder"
    );
    fail(&f, "workspace-list", true);
    let response = server.folders("w1");
    assert_eq!(response.status, 503);
    assert_eq!(response.error(), UNREACHABLE);
}

#[test]
fn a_new_channel_is_a_new_workspace_with_namedrop_active_and_in_the_index() {
    let f = fixture();
    let server = Server::start(&f);
    let response = server.create_channel("w1", "  Proto Chan ", "~/project/");
    assert_eq!(response.status, 201, "{}", response.body);
    let folder = namedrop::platform::fs::canonicalize(f.root.join("home/project")).unwrap();
    assert_eq!(
        response.json(),
        json!({"key": key("w4"), "workspace_id": "w4", "label": "Proto Chan"})
    );
    let calls = calls(&f);
    assert_eq!(
        calls[..2],
        [
            args(&["workspace", "list"]),
            args(&[
                "workspace",
                "create",
                "--cwd",
                folder.to_str().unwrap(),
                "--label",
                "Proto Chan",
                "--no-focus",
            ]),
        ]
    );
    assert!(
        calls[2..].contains(&args(&["pane", "list", "--workspace", "w4"])),
        "activation discovered the new workspace: {calls:?}"
    );
    assert!(!calls.iter().any(|call| call[1] == "close"), "{calls:?}");
    assert_eq!(
        f.count(
            "SELECT COUNT(*) FROM worktrees WHERE session_socket_id = 'socket-a' \
             AND worktree_id = 'w4' AND activated = 1 AND deactivated = 0"
        ),
        1
    );
    let spaces = server.request("GET", "/api/spaces", &[("Cookie", &server.cookie)], "");
    assert!(
        spaces
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|space| space["key"] == key("w4")),
        "{}",
        spaces.body
    );
}

/// A request as Tailscale Serve hands it to the loopback listener: the
/// tailnet name as Host, and the login Serve authenticated.
fn over_the_tailnet(
    login: &'static str,
    origin: &'static str,
) -> [(&'static str, &'static str); 4] {
    [
        ("Host", "fixture.tail0000.ts.net"),
        ("Tailscale-User-Login", login),
        ("X-Forwarded-For", "100.64.0.1"),
        ("Origin", origin),
    ]
}

#[test]
fn a_channel_is_created_through_the_tailnet_link_by_its_owner_only() {
    let f = fixture();
    let backend_port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::create_dir_all(f.state.join("dashboard")).unwrap();
    fs::write(
        f.state.join("dashboard/tailscale.json"),
        json!({
            "version": 1,
            "state": "enabled",
            "handler": {
                "dns_name": "fixture.tail0000.ts.net",
                "https_port": 443,
                "owner_login": "owner@example.com",
                "backend_port": backend_port,
            },
        })
        .to_string(),
    )
    .unwrap();
    let server = Server::start(&f);
    assert_eq!(server.port, backend_port);
    let path = format!("/w/{}/channels", key("w1"));
    let body = json!({"name": "From my phone", "folder": "~/project"});
    const OWN: &str = "https://fixture.tail0000.ts.net";
    for (why, via) in [
        (
            "another tailnet login",
            over_the_tailnet("guest@example.com", OWN),
        ),
        (
            "a page on another site",
            over_the_tailnet("owner@example.com", "https://elsewhere.example"),
        ),
    ] {
        assert_eq!(server.post_with(&path, &body, &via).status, 403, "{why}");
    }
    let owner = over_the_tailnet("owner@example.com", OWN);
    let no_token = server.request(
        "POST",
        &path,
        &[
            &owner[..],
            &[
                ("Cookie", server.cookie.as_str()),
                ("Content-Type", "application/json"),
            ],
        ]
        .concat(),
        &body.to_string(),
    );
    assert_eq!(no_token.status, 403, "the owner still needs the CSRF token");
    assert!(creations(&f).is_empty(), "{:?}", creations(&f));
    let response = server.post_with(&path, &body, &owner);
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(response.json()["label"], "From my phone");
    let created = creations(&f);
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0][..2], ["workspace", "create"]);
}

#[test]
fn a_refused_channel_reads_plainly_and_creates_no_workspace() {
    let f = fixture();
    let server = Server::start(&f);
    let home = f.root.join("home");
    let cases = [
        (
            "Proto",
            "~/missing",
            400,
            "That folder doesn't exist. Namedrop never creates folders.",
        ),
        (
            "Proto",
            "~/notes.txt",
            400,
            "That path is a file, not a folder.",
        ),
        (
            "Proto",
            "home/project",
            400,
            "Type the folder's full path, starting with / or ~.",
        ),
        (
            "Proto",
            "~nobody/project",
            400,
            "Type the folder's full path, starting with / or ~.",
        ),
        ("   ", "~/project", 400, "Give the channel a name."),
        (
            &"n".repeat(65),
            "~/project",
            400,
            "A channel name can be up to 64 characters.",
        ),
        (
            " ALL ",
            "~/project",
            400,
            "A channel name needs a letter or a digit, and it can't be \"all\".",
        ),
        (
            "--",
            "~/project",
            400,
            "A channel name needs a letter or a digit, and it can't be \"all\".",
        ),
        (
            "WS1",
            "~/project",
            409,
            "Another channel is already named #ws1. Pick a different name.",
        ),
        (
            " Ws2 ",
            &home.join("project").display().to_string(),
            409,
            "Another channel is already named #ws2. Pick a different name.",
        ),
    ];
    for (name, folder, status, sentence) in cases {
        let response = server.create_channel("w1", name, folder);
        assert_eq!(
            (response.status, response.error()),
            (status, sentence.to_owned()),
            "{name} {folder}"
        );
    }
    fail(&f, "workspace-list", true);
    let response = server.create_channel("w1", "Proto", "~/project");
    assert_eq!(
        (response.status, response.error()),
        (503, UNREACHABLE.to_owned())
    );
    assert_eq!(creations(&f), Vec::<Vec<String>>::new());
    let malformed = server.post_with(
        &format!("/w/{}/channels", key("w1")),
        &json!({"name": "Proto", "folder": "~/project", "extra": 1}),
        &[],
    );
    assert_eq!(malformed.status, 400);
}

#[test]
fn a_channel_whose_activation_fails_is_closed_again() {
    let f = fixture();
    let server = Server::start(&f);
    fail(&f, "worktree-list", true);
    let response = server.create_channel("w1", "Proto", "~/project");
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(
        response.error(),
        "Namedrop couldn't activate in the new workspace, so it was closed again. Try again."
    );
    let folder = namedrop::platform::fs::canonicalize(f.root.join("home/project")).unwrap();
    assert_eq!(
        creations(&f),
        [
            args(&[
                "workspace",
                "create",
                "--cwd",
                folder.to_str().unwrap(),
                "--label",
                "Proto",
                "--no-focus"
            ]),
            args(&["workspace", "close", "w4"]),
        ]
    );
    assert!(
        !read_state(&f)["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workspace| workspace["id"] == "w4")
    );
}

#[test]
fn a_new_agent_gets_its_own_tab_its_name_and_only_the_plain_command() {
    let f = fixture();
    let server = Server::start(&f);
    let repo = f.root.join("repo").display().to_string();
    for (kind, name, persona, pane, command) in [
        (
            "claude",
            "@coder",
            Some("$(touch pwned); `id` && echo"),
            "w1:p4",
            Some("claude"),
        ),
        ("codex", "helper", None, "w1:p5", Some("codex")),
        ("terminal", "shell", Some("  "), "w1:p6", None),
    ] {
        let before = creations(&f).len();
        let response = server.add_agent(
            "w1",
            json!({"kind": kind, "name": name, "persona": persona}),
        );
        assert_eq!(response.status, 201, "{}", response.body);
        let alias = name.trim_start_matches('@');
        let address_id = f
            .text(&format!(
                "SELECT address_id FROM pane_bindings WHERE worktree_id = 'w1' \
                 AND pane_id = '{pane}' AND active = 1"
            ))
            .unwrap_or_else(|| panic!("{pane} is not bound"));
        assert_eq!(
            response.json(),
            json!({"address_id": address_id, "alias": alias})
        );
        let mut expected = vec![args(&[
            "tab",
            "create",
            "--workspace",
            "w1",
            "--cwd",
            &repo,
            "--label",
            &format!("@{alias}"),
            "--no-focus",
        ])];
        if let Some(command) = command {
            expected.push(args(&["pane", "run", pane, command]));
        }
        assert_eq!(creations(&f)[before..], expected[..], "{kind}");
        assert_eq!(
            f.text(&format!(
                "SELECT pane_type || ':' || COALESCE(persona, '') FROM pane_addresses \
                 WHERE worktree_id = 'w1' AND address_id = '{address_id}'"
            )),
            Some(format!(
                "{}:{}",
                if kind == "terminal" {
                    "terminal"
                } else {
                    "agent"
                },
                persona.map(str::trim).unwrap_or_default()
            )),
            "{kind}"
        );
    }
    assert!(
        calls(&f)
            .iter()
            .filter(|call| call[..2] == ["pane", "run"])
            .all(|call| call.len() == 4 && matches!(call[3].as_str(), "claude" | "codex")),
        "no request text reaches a command"
    );
}

/// With `claude_command` set, a new Claude Code agent starts that program,
/// so it uses the account the program selects. A setting that cannot be
/// used refuses before any tab opens, rather than typing `claude`.
#[test]
#[cfg_attr(windows, ignore = "not yet ported to Windows")]
fn a_new_claude_agent_starts_the_program_claude_command_names() {
    let f = fixture();
    let server = Server::start(&f);
    let settings = f
        .root
        .join("home/.config/herdr/plugins/config/namedrop/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let last_run = || {
        calls(&f)
            .into_iter()
            .rev()
            .find(|call| call[..2] == ["pane", "run"])
            .map(|call| call[3].clone())
    };
    // An ordinary path is typed bare, which every shell runs; one that needs
    // quoting is single-quoted, a quote inside it included.
    let plain = f.root.join("bin/claude-launcher");
    let quoted = f.root.join("bin dir/it's claude");
    for (name, launcher, typed) in [
        ("coder", &plain, plain.display().to_string()),
        (
            "reviewer",
            &quoted,
            format!(
                "'{}'",
                quoted.display().to_string().replace('\'', "'\"'\"'")
            ),
        ),
    ] {
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        executable::write_executable(launcher, "#!/bin/sh\n");
        fs::write(&settings, json!({"claude_command": launcher}).to_string()).unwrap();
        let response = server.add_agent(
            "w1",
            json!({"kind": "claude", "name": name, "persona": null}),
        );
        assert_eq!(response.status, 201, "{}", response.body);
        assert_eq!(last_run(), Some(typed), "{name}");
    }

    // A setting that cannot be used, or a program a shell line cannot hold,
    // refuses before any tab opens.
    let tabbed = f.root.join("bin/claude\tlauncher");
    executable::write_executable(&tabbed, "#!/bin/sh\n");
    for (settings_text, reason) in [
        (
            r#"{"claude_command":"missing-launcher"}"#.to_owned(),
            "claude_command missing-launcher is not on PATH",
        ),
        (
            json!({"claude_command": tabbed}).to_string(),
            "which a shell line cannot hold",
        ),
    ] {
        fs::write(&settings, &settings_text).unwrap();
        let before = creations(&f).len();
        let response = server.add_agent(
            "w1",
            json!({"kind": "claude", "name": "other", "persona": null}),
        );
        assert_eq!(response.status, 409, "{settings_text}: {}", response.body);
        assert!(
            response.error().contains(reason),
            "{settings_text}: {}",
            response.body
        );
        assert_eq!(creations(&f).len(), before, "a refused agent opens no tab");
    }
}

#[test]
fn a_refused_agent_reads_plainly_and_opens_no_tab() {
    let f = fixture();
    let server = Server::start(&f);
    let agent = |name: &str| json!({"kind": "claude", "name": name, "persona": null});
    for (workspace, body, status, sentence) in [
        (
            "w1",
            agent("Code Reviewer"),
            400,
            "A name uses lowercase letters, digits and single hyphens, like code-reviewer.",
        ),
        (
            "w1",
            json!({"kind": "bash", "name": "x", "persona": null}),
            400,
            "Pick Claude Code, Codex or a terminal.",
        ),
        (
            "w1",
            json!({"kind": "claude", "name": "x", "persona": "p".repeat(1_001)}),
            400,
            "A persona can be up to 1,000 characters.",
        ),
        (
            "w1",
            json!({"kind": "claude", "name": "x", "persona": "a\u{202E}b"}),
            400,
            "A persona can't contain control or invisible characters.",
        ),
        (
            "w1",
            agent("@lead"),
            409,
            "@lead is already in use in this channel. Pick a different name.",
        ),
        (
            "w2",
            agent("coder"),
            409,
            "Namedrop is paused in this channel. Resume it, then add the agent.",
        ),
        (
            "w3",
            agent("coder"),
            409,
            "Namedrop isn't active in this channel.",
        ),
    ] {
        let response = server.add_agent(workspace, body);
        assert_eq!(
            (response.status, response.error()),
            (status, sentence.to_owned()),
            "{workspace}"
        );
    }
    f.sql("UPDATE pane_addresses SET retired = 1 WHERE address_id = 'address-w1-planner'");
    f.rename("w1", "lead", "lead-two");
    for (name, sentence) in [
        (
            "planner",
            "@planner was retired in this channel and can't be used again. Pick a different name.",
        ),
        (
            "lead",
            "@lead was renamed to @lead-two in this channel and can't be used again. Pick a different name.",
        ),
    ] {
        let response = server.add_agent("w1", agent(name));
        assert_eq!(
            (response.status, response.error()),
            (409, sentence.to_owned())
        );
    }
    let mut state = herdr_state(&f);
    let gone = f.root.join("gone");
    state["panes"][0]["cwd"] = json!(gone);
    write_state(&f, &state);
    let response = server.add_agent("w1", agent("coder"));
    assert_eq!(
        (response.status, response.error()),
        (
            409,
            format!(
                "This channel's folder no longer exists: {}.",
                gone.display()
            )
        )
    );
    state["workspaces"] = json!([{"id": "w2", "label": "ws2"}]);
    write_state(&f, &state);
    let response = server.add_agent("w1", agent("coder"));
    assert_eq!(
        (response.status, response.error()),
        (404, "This channel's workspace is closed.".to_owned())
    );
    fail(&f, "workspace-list", true);
    let response = server.add_agent("w1", agent("coder"));
    assert_eq!(
        (response.status, response.error()),
        (503, UNREACHABLE.to_owned())
    );
    fail(&f, "workspace-list", false);
    write_state(&f, &herdr_state(&f));
    fail(&f, "tab-create", true);
    let response = server.add_agent("w1", agent("coder"));
    assert_eq!(
        (response.status, response.error()),
        (
            500,
            "Herdr couldn't open a tab for the agent. Try again.".to_owned()
        )
    );
    assert_eq!(
        creations(&f),
        [args(&[
            "tab",
            "create",
            "--workspace",
            "w1",
            "--cwd",
            &f.root.join("repo").display().to_string(),
            "--label",
            "@coder",
            "--no-focus"
        ])],
        "only the failed create reached Herdr"
    );
}

#[test]
fn an_agent_that_cannot_be_named_has_its_tab_closed_again() {
    let f = fixture();
    let server = Server::start(&f);
    fail(&f, "worktree-list", true);
    let response = server.add_agent(
        "w1",
        json!({"kind": "claude", "name": "coder", "persona": null}),
    );
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(
        response.error(),
        "Namedrop couldn't name the new pane, so its tab was closed again. Try again."
    );
    let created = creations(&f);
    assert_eq!(created.len(), 2, "{created:?}");
    assert_eq!(created[0][..2], ["tab", "create"]);
    assert_eq!(created[1], args(&["tab", "close", "w1:t4"]));
    assert!(
        !read_state(&f)["panes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pane| pane["tab_id"] == "w1:t4")
    );
}

#[test]
fn an_agent_whose_name_was_saved_before_a_later_step_failed_keeps_its_tab() {
    let f = fixture();
    let server = Server::start(&f);
    fail(&f, "report-metadata", true);
    let response = server.add_agent(
        "w1",
        json!({"kind": "claude", "name": "coder", "persona": null}),
    );
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(response.json()["alias"], "coder");
    let created = creations(&f);
    assert!(
        !created.iter().any(|call| call[..2] == ["tab", "close"]),
        "closing the tab of a named pane would use the name up: {created:?}"
    );
    assert!(
        calls(&f).contains(&args(&["pane", "run", "w1:p4", "claude"])),
        "the named pane still gets its agent"
    );
}

/// Moves a workspace's first pane, as `cd` in it does.
fn move_first_pane(f: &Fixture, workspace: &str, cwd: &Path) {
    fs::create_dir_all(cwd).unwrap();
    let mut state = read_state(f);
    let pane = state["panes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pane| pane["workspace_id"] == workspace)
        .unwrap();
    pane["cwd"] = json!(cwd);
    write_state(f, &state);
}

/// The folder each new tab was opened in, in order.
fn tab_folders(f: &Fixture) -> Vec<String> {
    creations(f)
        .into_iter()
        .filter(|call| call[..2] == ["tab", "create"])
        .map(|call| call[call.iter().position(|word| word == "--cwd").unwrap() + 1].clone())
        .collect()
}

fn coder(name: &str) -> Value {
    json!({"kind": "claude", "name": name, "persona": null})
}

#[test]
fn a_channel_keeps_the_folder_it_was_created_in_wherever_its_first_pane_goes() {
    let f = fixture();
    let server = Server::start(&f);
    let project = namedrop::platform::fs::canonicalize(f.root.join("home/project")).unwrap();
    let response = server.create_channel("w1", "Proto", "~/project");
    assert_eq!(response.status, 201, "{}", response.body);
    move_first_pane(&f, "w4", &f.root.join("elsewhere"));
    let response = server.add_agent("w4", coder("coder"));
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(tab_folders(&f), [project.to_str().unwrap()]);
    assert_eq!(
        server.channel_folder("w4").json(),
        json!({"folder": project}),
        "the Add agent form is told the same folder"
    );
    assert_eq!(
        server.folders("w1").json(),
        json!({"folders": [project, f.root.join("checkout"), f.root.join("repo")]}),
        "the list offers the channel's folder, not where its pane went"
    );
}

#[test]
fn a_workspace_made_elsewhere_opens_agents_where_its_first_one_opened() {
    let f = fixture();
    let server = Server::start(&f);
    let repo = f.root.join("repo");
    let response = server.add_agent("w1", coder("coder"));
    assert_eq!(response.status, 201, "{}", response.body);
    move_first_pane(&f, "w1", &f.root.join("moved"));
    let response = server.add_agent("w1", coder("reviewer"));
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(
        tab_folders(&f),
        [repo.to_str().unwrap(), repo.to_str().unwrap()],
        "the folder its first agent opened in is the channel's from then on"
    );
    assert_eq!(server.channel_folder("w1").json(), json!({"folder": repo}));
    move_first_pane(&f, "w2", &f.root.join("moved"));
    assert_eq!(
        server.channel_folder("w2").json(),
        json!({"folder": f.root.join("moved")}),
        "with no agent added yet and no checkout, Herdr only knows where the pane is"
    );
    assert_eq!(server.channel_folder("w9").status, 404);
}

#[test]
fn a_folder_that_goes_before_herdr_is_asked_is_refused_and_makes_no_workspace() {
    let f = fixture();
    let server = Server::start(&f);
    let going = f.root.join("home/going");
    fs::create_dir_all(&going).unwrap();
    // The folder is there when the request is read, and gone by the time
    // the server has listed Herdr's workspaces.
    fs::write(f.root.join("vanish-on-list"), going.to_str().unwrap()).unwrap();
    let response = server.create_channel("w1", "Proto", "~/going");
    assert_eq!(response.status, 400, "{}", response.body);
    assert_eq!(
        response.error(),
        "That folder doesn't exist. Namedrop never creates folders."
    );
    assert!(creations(&f).is_empty(), "{:?}", creations(&f));
}

#[test]
fn a_workspace_or_tab_herdr_opened_in_another_folder_is_closed_again() {
    let f = fixture();
    let server = Server::start(&f);
    fail(&f, "ignore-cwd", true);
    let response = server.create_channel("w1", "Proto", "~/project");
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(
        response.error(),
        "Herdr didn't open the workspace in that folder, so it was closed again. Check the folder, then try again."
    );
    let created = creations(&f);
    assert_eq!(created.len(), 2, "{created:?}");
    assert_eq!(created[1], args(&["workspace", "close", "w4"]));
    assert_eq!(
        f.count("SELECT COUNT(*) FROM worktrees WHERE worktree_id = 'w4'"),
        0,
        "Namedrop was never activated in the home folder"
    );
    let response = server.add_agent("w1", coder("coder"));
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(
        response.error(),
        "Herdr didn't open the tab in this channel's folder, so it was closed again. Try again."
    );
    let created = creations(&f);
    assert_eq!(created.len(), 4, "{created:?}");
    assert_eq!(created[2][..2], ["tab", "create"]);
    assert_eq!(created[3][..2], ["tab", "close"]);
    assert_eq!(
        f.count("SELECT COUNT(*) FROM alias_claims WHERE alias = 'coder'"),
        0,
        "the pane was closed before it was named"
    );
}

#[test]
fn a_channel_whose_activation_fails_after_it_was_saved_is_not_left_active() {
    let f = fixture();
    let server = Server::start(&f);
    // Activation saves the space, then finishes its first reconciliation.
    // This makes that last write fail, as a busy database can.
    f.sql(
        "CREATE TRIGGER fail_first_reconciliation BEFORE UPDATE ON reconciliation_epochs
         WHEN NEW.worktree_id = 'w4' AND NEW.completed = 1
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
    );
    let response = server.create_channel("w1", "Proto", "~/project");
    assert_eq!(response.status, 500, "{}", response.body);
    assert_eq!(
        response.error(),
        "Namedrop couldn't activate in the new workspace, so it was closed again. Try again."
    );
    assert_eq!(
        creations(&f).last().unwrap(),
        &args(&["workspace", "close", "w4"])
    );
    assert_eq!(
        f.count("SELECT COUNT(*) FROM worktrees WHERE worktree_id = 'w4'"),
        1,
        "the activation had been saved before it failed"
    );
    assert_eq!(
        f.count(
            "SELECT COUNT(*) FROM worktrees WHERE worktree_id = 'w4' \
             AND activated = 1 AND deactivated = 0"
        ),
        0,
        "the closed workspace is not left as an active space"
    );
    let kept = fs::read_to_string(f.state.join("dashboard/channel-folders.json"));
    assert!(
        kept.map_or(true, |kept| !kept.contains("\"w4\"")),
        "no folder is kept for a channel that was not made"
    );
}

fn snapshots(server: &Server, workspace: &str) -> std::sync::mpsc::Receiver<Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    write!(
        stream,
        "GET /w/{}/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\n\r\n",
        key(workspace),
        server.port,
        server.cookie
    )
    .unwrap();
    let (frames, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut buffered = String::new();
        let mut chunk = [0; 65536];
        loop {
            let Ok(read) = stream.read(&mut chunk) else {
                return;
            };
            if read == 0 {
                return;
            }
            buffered.push_str(&String::from_utf8_lossy(&chunk[..read]));
            while let Some(end) = buffered.find("\n\n") {
                let event: String = buffered.drain(..end + 2).collect();
                if let Some(data) = event.lines().find_map(|line| line.strip_prefix("data: "))
                    && let Ok(frame) = serde_json::from_str::<Value>(data)
                    && frame.get("attention").is_some()
                    && frames.send(frame).is_err()
                {
                    return;
                }
            }
        }
    });
    received
}

fn starting_card(frame: &Value) -> Option<Value> {
    frame["attention"]
        .as_array()?
        .iter()
        .find(|card| card["source_kind"] == "agent_start")
        .cloned()
}

/// Herdr starts reporting an agent session for the pane, as it does once a
/// Claude reaches its prompt.
fn report_session(f: &Fixture, pane_id: &str, session: &str) {
    let mut state = read_state(f);
    let pane = state["panes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pane| pane["pane_id"] == pane_id)
        .unwrap();
    pane["agent"] = json!("claude");
    pane["agent_status"] = json!("idle");
    pane["agent_session"] = json!({"value": session});
    write_state(f, &state);
}

fn named_sessions(f: &Fixture, address_id: &str, session: &str) -> i64 {
    f.count(&format!(
        "SELECT COUNT(*) FROM agent_session_observations WHERE worktree_id = 'w1' \
         AND address_id = '{address_id}' AND agent_session_id = '{session}'"
    ))
}

#[test]
fn an_agent_started_in_a_channel_then_turned_off_never_turns_it_back_on() {
    let f = fixture();
    let server = Server::start(&f);
    let response = server.add_agent(
        "w1",
        json!({"kind": "claude", "name": "coder", "persona": null}),
    );
    assert_eq!(response.status, 201, "{}", response.body);
    let address_id = response.json()["address_id"].as_str().unwrap().to_owned();
    let deactivated = || f.count("SELECT deactivated FROM worktrees WHERE worktree_id = 'w1'");
    f.sql("UPDATE worktrees SET deactivated = 1 WHERE worktree_id = 'w1'");
    report_session(&f, "w1:p4", "session-coder");
    // The watcher looks every two seconds; three looks name a live launch.
    thread::sleep(Duration::from_secs(6));
    assert_eq!(deactivated(), 1, "naming the pane would activate the space");
    assert_eq!(named_sessions(&f, &address_id, "session-coder"), 0);
    f.sql("UPDATE worktrees SET deactivated = 0 WHERE worktree_id = 'w1'");
    thread::sleep(Duration::from_secs(6));
    assert_eq!(
        named_sessions(&f, &address_id, "session-coder"),
        0,
        "the launch ended when the space was turned off"
    );
}

#[test]
fn an_agent_that_has_not_connected_needs_the_person_until_its_session_is_named() {
    let f = fixture();
    let server = Server::start(&f);
    let frames = snapshots(&server, "w1");
    let started = Instant::now();
    let response = server.add_agent(
        "w1",
        json!({"kind": "claude", "name": "coder", "persona": null}),
    );
    assert_eq!(response.status, 201, "{}", response.body);
    let address_id = response.json()["address_id"].as_str().unwrap().to_owned();
    let card = loop {
        let frame = frames
            .recv_timeout(Duration::from_secs(30))
            .expect("a snapshot with the card");
        if let Some(card) = starting_card(&frame) {
            assert_eq!(frame["health"]["level"], "needs_you", "{frame}");
            break card;
        }
    };
    assert!(
        started.elapsed() >= Duration::from_secs(20),
        "the card waits 20 seconds"
    );
    assert_eq!(card["attention_id"], format!("agent-start-{address_id}"));
    assert_eq!(card["source_id"], address_id);
    assert_eq!(
        card["response"],
        json!({"kind": "pane", "address_id": address_id})
    );
    assert_eq!(
        card["summary"]["text"],
        "Finish Claude's setup in @coder's pane"
    );
    report_session(&f, "w1:p4", "session-coder");
    wait_for("the reported session to be named", || {
        named_sessions(&f, &address_id, "session-coder") > 0
    });
    loop {
        let frame = frames
            .recv_timeout(Duration::from_secs(15))
            .expect("a snapshot without the card");
        if starting_card(&frame).is_none() {
            break;
        }
    }
}
