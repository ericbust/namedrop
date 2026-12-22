use super::*;
use std::{collections::HashMap, sync::Mutex};

#[cfg(windows)]
#[test]
fn rex_named_pipe_claim_accepts_only_local_addresses() {
    for address in [r"\\.\pipe\nd test", "npipe:////./pipe/nd%20test"] {
        let process = Scripted::default().var("REX_SERVER", address);
        assert_eq!(
            rex_socket(&process).unwrap(),
            Path::new(r"\\.\pipe\nd test")
        );
    }
    for address in [
        "npipe:////host/pipe/test",
        "npipe:////./pipe/child/name",
        "npipe:///C:/file",
    ] {
        assert!(rex_socket(&Scripted::default().var("REX_SERVER", address)).is_none());
    }
}

const REX: &str = "/tmp/rex/s.sock";
const HERDR: &str = "/tmp/herdr/h.sock";
const SERVER: u32 = 300;
const HERDR_SERVER: u32 = 200;
const BLOCK: &str = "block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f";
const SESSION: &str = "session:5b1d2c3e-4f60-4718-8a9b-0c1d2e3f4a5b";
const CANONICAL: &str = "rex:/private/tmp/rex/s.sock";

/// A process with scripted variables, ancestors, and socket answers. A
/// socket it has no answer for fails the test when probed.
#[derive(Default)]
struct Scripted {
    vars: HashMap<String, String>,
    id: u32,
    ancestors: Vec<u32>,
    rex_responder: Option<u32>,
    peers: HashMap<PathBuf, Result<u32, i32>>,
    claimed: Option<Result<Claimed, String>>,
    hc_claimed: Option<Result<HcClaimed, HcIdentityFailure>>,
    probed: Mutex<Vec<PathBuf>>,
    peer_replies: Mutex<HashMap<PathBuf, std::collections::VecDeque<Result<u32, i32>>>>,
    incarnations: HashMap<u32, String>,
}

impl Scripted {
    fn var(mut self, name: &str, value: &str) -> Self {
        self.vars.insert(name.to_owned(), value.to_owned());
        self
    }

    /// The Rex claim of `BLOCK`, on the server `REX_SERVER` names. Rex
    /// 0.1.0-preview.23 and later set no `REX_SESSION`: the server names the
    /// block's session.
    fn in_block(self) -> Self {
        self.var("REX_BLOCK", BLOCK)
            .var("REX_SERVER", &format!("unix://{REX}"))
    }

    fn id(mut self, id: u32) -> Self {
        self.id = id;
        self
    }

    fn ancestors(mut self, ancestors: &[u32]) -> Self {
        self.ancestors = ancestors.to_vec();
        self
    }

    fn peer(mut self, socket: &str, answer: Result<u32, i32>) -> Self {
        self.peers.insert(PathBuf::from(socket), answer);
        self
    }

    /// The server's answer about the block: its canonical endpoint, its pid,
    /// and the block's child.
    fn child(mut self, server: u32, child: u32) -> Self {
        self.claimed = Some(Ok(Claimed {
            endpoint: Endpoint::parse(CANONICAL),
            session: SESSION.to_owned(),
            server,
            child,
            caller: Caller::default(),
        }));
        self
    }

    /// `pid` is alive and started at `start`.
    fn started(mut self, pid: u32, start: u64) -> Self {
        self.incarnations.insert(pid, format!("{pid}@{start}"));
        self
    }

    fn probed(&self) -> Vec<PathBuf> {
        self.probed.lock().unwrap().clone()
    }
}

impl Inherited for Scripted {
    fn var(&self, name: &str) -> Option<OsString> {
        self.vars.get(name).map(OsString::from)
    }

    fn id(&self) -> u32 {
        self.id
    }

    fn ancestors(&self) -> Vec<u32> {
        self.ancestors.clone()
    }

    fn peer(&self, socket: &Path) -> io::Result<u32> {
        self.probed.lock().unwrap().push(socket.to_owned());
        let reply = self
            .peer_replies
            .lock()
            .unwrap()
            .get_mut(socket)
            .and_then(|replies| replies.pop_front());
        match reply.as_ref().or_else(|| self.peers.get(socket)) {
            Some(Ok(pid)) => Ok(*pid),
            Some(Err(errno)) => Err(crate::platform::os_error(*errno)),
            None => panic!("{} was probed and has no answer", socket.display()),
        }
    }

    fn rex_peer(&self, socket: &Path) -> io::Result<u32> {
        self.rex_responder
            .map(Ok)
            .unwrap_or_else(|| self.peer(socket))
    }

    fn claimed(&self, socket: &Path, block: &str) -> Result<Claimed, String> {
        assert_eq!(
            (socket, block),
            (Path::new(REX), BLOCK),
            "the claim is verified on the socket that proved the ancestor"
        );
        self.claimed
            .clone()
            .unwrap_or_else(|| panic!("the block was read with no scripted answer"))
    }

    fn hc_claimed(&self, socket: &Path, terminal: &str) -> Result<HcClaimed, HcIdentityFailure> {
        let expected = if cfg!(windows) && socket.is_absolute() {
            r"\\.\pipe\hc.sock"
        } else {
            "/tmp/hc.sock"
        };
        assert_eq!((socket, terminal), (Path::new(expected), "t7"));
        self.hc_claimed
            .clone()
            .expect("hc identity was not scripted")
    }

    fn incarnation(&self, pid: u32) -> Option<String> {
        self.incarnations.get(&pid).cloned()
    }
}

/// The place of `BLOCK`, verified for a process whose ancestors are a
/// plain block's.
fn rex_place() -> Home {
    rex_place_under(&[110, SERVER, 1])
}

fn rex_place_under(ancestors: &[u32]) -> Home {
    Home::Rex(Place {
        endpoint: Endpoint::parse(CANONICAL),
        space: Some(SpaceId::new(SESSION)),
        pane: Some(PaneId::new(BLOCK)),
        caller: Some(Box::new(Caller::default().of(ancestors.to_vec()))),
    })
}

fn resolved(process: &Scripted) -> Result<Home, String> {
    resolve(&Flags::default(), process)
}

/// What a Rex block's process sees: the block's child 110, under the Rex
/// server `SERVER`, and nothing else claimed.
fn plain_block() -> Scripted {
    Scripted::default()
        .in_block()
        .ancestors(&[110, SERVER, 1])
        .peer(REX, Ok(SERVER))
        .child(SERVER, 110)
}

#[test]
fn every_row_of_the_home_table_picks_its_home() {
    let refused = libc::ECONNREFUSED;
    let rows: Vec<(&str, Scripted, Result<Home, &str>)> = vec![
        ("a plain Rex block", plain_block(), Ok(rex_place())),
        (
            "a shell in a Herdr pane inside a Rex block",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .var("HERDR_WORKSPACE_ID", "w1")
                .var("HERDR_PANE_ID", "w1:p1")
                .ancestors(&[120, HERDR_SERVER, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Ok(HERDR_SERVER)),
            Ok(Home::Herdr),
        ),
        (
            "a Herdr workspace action, with no pane",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .var("HERDR_WORKSPACE_ID", "w1")
                .ancestors(&[HERDR_SERVER, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Ok(HERDR_SERVER))
                .child(SERVER, HERDR_SERVER),
            Ok(Home::Herdr),
        ),
        (
            "a block of a Rex server started from a Herdr pane",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .var("HERDR_PANE_ID", "w1:p1")
                .ancestors(&[110, SERVER, 120, HERDR_SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Ok(HERDR_SERVER))
                .child(SERVER, 110),
            Ok(rex_place_under(&[110, SERVER, 120, HERDR_SERVER, 1])),
        ),
        (
            "a Rex block whose HERDR_SOCKET_PATH names a live Herdr elsewhere",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .var("HERDR_PANE_ID", "elsewhere")
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Ok(HERDR_SERVER))
                .child(SERVER, 110),
            Ok(rex_place()),
        ),
        (
            "a Rex block whose HERDR_SOCKET_PATH names no socket",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Err(libc::ENOENT))
                .child(SERVER, 110),
            Ok(rex_place()),
        ),
        (
            "Herdr's default socket missing, which proves nothing",
            Scripted::default()
                .in_block()
                .var("HOME", "/home/u")
                .var("HERDR_WORKSPACE_ID", "w1")
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer("/home/u/.config/herdr/herdr.sock", Err(libc::ENOENT)),
            Ok(Home::Herdr),
        ),
        (
            "a live Herdr on its default socket that is not an ancestor",
            Scripted::default()
                .in_block()
                .var("XDG_CONFIG_HOME", "/home/u/config")
                .var("HERDR_PANE_ID", "w1:p1")
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer("/home/u/config/herdr/herdr.sock", Ok(HERDR_SERVER)),
            Ok(Home::Herdr),
        ),
        (
            "Herdr refuses, as a full listener does",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Err(refused)),
            Ok(Home::Herdr),
        ),
        (
            "Herdr's socket denied",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Err(libc::EPERM)),
            Ok(Home::Herdr),
        ),
        (
            "Rex's socket refused, with a Herdr name",
            Scripted::default()
                .in_block()
                .var("HERDR_PANE_ID", "w1:p1")
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[120, HERDR_SERVER, 1])
                .peer(REX, Err(refused))
                .peer(HERDR, Ok(HERDR_SERVER)),
            Ok(Home::Herdr),
        ),
        (
            "Rex's server live and not an ancestor, with a Herdr name",
            Scripted::default()
                .in_block()
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[120, HERDR_SERVER, 1])
                .peer(REX, Ok(SERVER))
                .peer(HERDR, Ok(HERDR_SERVER)),
            Ok(Home::Herdr),
        ),
        (
            "Rex's socket denied, with a Herdr name",
            Scripted::default()
                .in_block()
                .var("HERDR_WORKSPACE_ID", "w1")
                .var("HERDR_SOCKET_PATH", HERDR)
                .ancestors(&[HERDR_SERVER, 1])
                .peer(REX, Err(libc::EPERM))
                .peer(HERDR, Ok(HERDR_SERVER)),
            Ok(Home::Herdr),
        ),
        (
            "Rex's socket refused, with no Herdr name",
            Scripted::default()
                .in_block()
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Err(refused)),
            Err(
                "REX_BLOCK=block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f is on a Rex server this process cannot find (REX_SERVER=unix:///tmp/rex/s.sock); start that server with REX_SERVER set",
            ),
        ),
        (
            "Rex's socket missing, with no Herdr name",
            Scripted::default()
                .in_block()
                .ancestors(&[110, 1])
                .peer(REX, Err(libc::ENOENT)),
            Err(
                "REX_BLOCK=block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f is on a Rex server this process cannot find (REX_SERVER=unix:///tmp/rex/s.sock); start that server with REX_SERVER set",
            ),
        ),
        (
            "a live Rex server that is not an ancestor, with no Herdr name",
            Scripted::default()
                .in_block()
                .ancestors(&[110, 1])
                .peer(REX, Ok(SERVER)),
            Err(
                "REX_BLOCK=block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f is on a Rex server this process cannot find (REX_SERVER=unix:///tmp/rex/s.sock); start that server with REX_SERVER set",
            ),
        ),
        (
            "Rex's socket denied, with no Herdr name",
            Scripted::default()
                .in_block()
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Err(libc::EACCES)),
            Err(
                "the agent's sandbox denies the Rex socket that REX_SERVER=unix:///tmp/rex/s.sock names, and no Namedrop hook has bound REX_BLOCK=block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f yet",
            ),
        ),
        (
            "a block whose child is not an ancestor",
            Scripted::default()
                .in_block()
                .id(100)
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .child(SERVER, 111),
            Err(
                "REX_BLOCK=block:0f6c0d4e-1b5a-4f8e-9d2c-3a7b8c9d0e1f does not run this process: its child 111 is neither this process nor an ancestor",
            ),
        ),
        (
            "a block whose child is this process, as after a launcher's exec",
            Scripted::default()
                .in_block()
                .id(110)
                .ancestors(&[SERVER, 1])
                .peer(REX, Ok(SERVER))
                .child(SERVER, 110),
            Ok(rex_place_under(&[SERVER, 1])),
        ),
        (
            "a claim answered by a server that is not the ancestor probed",
            Scripted::default()
                .in_block()
                .ancestors(&[110, SERVER, 1])
                .peer(REX, Ok(SERVER))
                .child(301, 110),
            Err(
                "the Rex server at /tmp/rex/s.sock is process 301, not this process's ancestor 300",
            ),
        ),
    ];
    for (name, process, expected) in rows {
        assert_eq!(
            resolved(&process),
            expected.map_err(str::to_owned),
            "{name}"
        );
    }
}

#[test]
fn herdr_is_probed_only_when_a_herdr_location_name_is_set() {
    let block = plain_block().var("HERDR_PLUGIN_STATE_DIR", "/s");
    assert_eq!(resolved(&block), Ok(rex_place()));
    assert_eq!(block.probed(), [PathBuf::from(REX)]);
    let empty = plain_block()
        .var("HERDR_PANE_ID", "")
        .peer("/home/u/.config/herdr/herdr.sock", Ok(HERDR_SERVER))
        .var("HOME", "/home/u");
    assert_eq!(
        resolved(&empty),
        Ok(Home::Herdr),
        "an empty Herdr name is still a Herdr name, and its guessed socket is doubt"
    );
}

#[test]
fn rex_s_socket_is_rex_server_as_rex_reads_it_or_rex_s_default() {
    let encoded = Scripted::default()
        .var("REX_BLOCK", BLOCK)
        .var("REX_SESSION", SESSION)
        .var("REX_SERVER", "unix:///tmp/a%20b/s.sock")
        .ancestors(&[110, 1])
        .peer("/tmp/a b/s.sock", Err(libc::ECONNREFUSED));
    assert!(resolved(&encoded).is_err());
    assert_eq!(encoded.probed(), [PathBuf::from("/tmp/a b/s.sock")]);

    let bare = plain_block().var("REX_SERVER", REX);
    assert_eq!(
        resolved(&bare),
        Ok(rex_place()),
        "rex reads a bare absolute path as a Unix socket"
    );
    assert_eq!(bare.probed(), [PathBuf::from(REX)]);
    let literal = Scripted::default()
        .var("REX_BLOCK", BLOCK)
        .var("REX_SESSION", SESSION)
        .var("REX_SERVER", "/tmp/a%20b/s.sock")
        .ancestors(&[110, 1])
        .peer("/tmp/a%20b/s.sock", Err(libc::ECONNREFUSED));
    assert!(resolved(&literal).is_err());
    assert_eq!(
        literal.probed(),
        [PathBuf::from("/tmp/a%20b/s.sock")],
        "rex takes a bare path as written"
    );

    #[cfg(target_os = "macos")]
    let (variable, value, default) = (
        "HOME",
        "/Users/u",
        "/Users/u/Library/Application Support/rex/server.sock",
    );
    #[cfg(not(target_os = "macos"))]
    let (variable, value, default) = (
        "XDG_RUNTIME_DIR",
        "/run/user/7",
        "/run/user/7/rex/server.sock",
    );
    let defaulted = Scripted::default()
        .var("REX_BLOCK", BLOCK)
        .var("REX_SESSION", SESSION)
        .var(variable, value)
        .var("HERDR_SOCKET_PATH", HERDR)
        .ancestors(&[110, 1])
        .peer(default, Err(libc::ENOENT))
        .peer(HERDR, Err(libc::ENOENT));
    assert_eq!(
        resolved(&defaulted),
        Ok(Home::Herdr),
        "a missing default is doubt, not a missing server"
    );
    assert_eq!(
        defaulted.probed(),
        [PathBuf::from(default), PathBuf::from(HERDR)]
    );

    for server in [
        "devbox:7297",
        "127.0.0.1:7297",
        "devbox",
        "rex/s.sock",
        "unix:/tmp/rex/s.sock",
    ] {
        let elsewhere = Scripted::default()
            .var("REX_BLOCK", BLOCK)
            .var("REX_SESSION", SESSION)
            .var("REX_SERVER", server)
            .ancestors(&[110, 1]);
        assert!(
            resolved(&elsewhere).is_err(),
            "{server}: a server that is not a Unix socket is never an ancestor"
        );
        assert_eq!(elsewhere.probed(), Vec::<PathBuf>::new(), "{server}");
    }
}

#[test]
fn a_rex_home_takes_its_place_from_the_claim_and_no_location_name() {
    let block = plain_block()
        .var("NAMEDROP_ENDPOINT", "rex:/tmp/other.sock")
        .var("NAMEDROP_SPACE_ID", "session:other")
        .var("NAMEDROP_PANE_ID", "block:other")
        .var("HERDR_SOCKET_PATH", HERDR)
        .var("HERDR_PANE_ID", "w9:p9")
        .peer(HERDR, Err(libc::ENOENT));
    assert_eq!(resolved(&block), Ok(rex_place()));
}

#[test]
fn an_explicit_endpoint_decides_by_its_kind_with_no_probe() {
    let block = Scripted::default().in_block();
    let flags = |endpoint| Flags {
        endpoint: Some(endpoint),
        space: Some("session:s"),
        pane: Some("block:b"),
        plugin_state: None,
    };
    for endpoint in ["", "default", "/tmp/h.sock"] {
        assert_eq!(
            resolve(&flags(endpoint), &block),
            Ok(Home::Herdr),
            "{endpoint:?}"
        );
    }
    assert_eq!(
        resolve(&flags("rex:/tmp/r.sock"), &block),
        Ok(Home::Rex(Place {
            endpoint: Endpoint::parse("rex:/tmp/r.sock"),
            space: Some(SpaceId::new("session:s")),
            pane: Some(PaneId::new("block:b")),
            caller: None,
        }))
    );
    assert_eq!(block.probed(), Vec::<PathBuf>::new());
}

#[test]
fn a_flag_names_its_own_value_in_a_claimed_place() {
    let flags = Flags {
        endpoint: None,
        space: None,
        pane: Some("block:flag"),
        plugin_state: None,
    };
    assert_eq!(
        resolve(&flags, &plain_block()),
        Ok(Home::Rex(Place {
            endpoint: Endpoint::parse(CANONICAL),
            space: Some(SpaceId::new(SESSION)),
            pane: Some(PaneId::new("block:flag")),
            caller: Some(Box::new(Caller::default().of(vec![110, SERVER, 1]))),
        }))
    );
}

#[test]
fn without_a_rex_claim_the_set_of_names_decides() {
    let neutral = |endpoint: &str| {
        Scripted::default()
            .var("NAMEDROP_ENDPOINT", endpoint)
            .var("NAMEDROP_SPACE_ID", "session:s")
            .var("NAMEDROP_PANE_ID", "")
    };
    assert_eq!(
        resolved(&neutral("rex:/tmp/r.sock")),
        Ok(Home::Rex(Place {
            endpoint: Endpoint::parse("rex:/tmp/r.sock"),
            space: Some(SpaceId::new("session:s")),
            pane: None,
            caller: None,
        }))
    );
    assert_eq!(resolved(&neutral("/tmp/h.sock")), Ok(Home::Herdr));
    assert_eq!(
        resolved(&neutral("rex:/tmp/r.sock").var("HERDR_WORKSPACE_ID", "w1")),
        Ok(Home::Herdr),
        "a Herdr name hides every neutral one"
    );
    assert_eq!(
        resolved(&neutral("rex:/tmp/r.sock").var("REX_SESSION", SESSION)),
        Ok(Home::Rex(Place {
            endpoint: Endpoint::parse("rex:/tmp/r.sock"),
            space: Some(SpaceId::new("session:s")),
            pane: None,
            caller: None,
        })),
        "REX_SESSION alone is no claim"
    );
    assert_eq!(resolved(&Scripted::default()), Ok(Home::Herdr));
}

#[test]
fn every_home_gives_its_location_from_one_set_of_names() {
    let herdr = Scripted::default()
        .var("HERDR_SOCKET_PATH", "/h.sock")
        .var("HERDR_WORKSPACE_ID", "w1")
        .var("NAMEDROP_PANE_ID", "n1:p1")
        .var("NAMEDROP_ENDPOINT", "rex:/tmp/r.sock");
    assert_eq!(
        Home::Herdr.location(&herdr),
        Some(Location {
            endpoint: Some(Endpoint::parse("/h.sock")),
            space: Some(SpaceId::new("w1")),
            pane: None,
            names: Name::Herdr,
        }),
        "a Herdr name hides every neutral one"
    );
    let neutral = Scripted::default()
        .var("NAMEDROP_ENDPOINT", "/n.sock")
        .var("NAMEDROP_PANE_ID", "n1:p1");
    assert_eq!(
        Home::Herdr.location(&neutral),
        Some(Location {
            endpoint: Some(Endpoint::parse("/n.sock")),
            space: None,
            pane: Some(PaneId::new("n1:p1")),
            names: Name::Neutral,
        })
    );
    let Home::Rex(place) = rex_place() else {
        unreachable!()
    };
    assert_eq!(
        Home::Rex(place.clone()).location(&herdr),
        Some(Location {
            endpoint: Some(place.endpoint.clone()),
            space: place.space.clone(),
            pane: place.pane.clone(),
            names: Name::Neutral,
        }),
        "a Rex place reads no name"
    );
    let deferral = Deferral {
        endpoint: place.endpoint,
        space: SpaceId::new(SESSION),
        pane: PaneId::new(BLOCK),
    };
    assert_eq!(Home::RexDeferred(deferral).location(&herdr), None);
}

/// `ThisProcess` reads the real environment and sockets, so only `fn main`
/// builds it and only `mux::home` defines it. A test that named it would
/// choose its home from the developer's own terminal.
mod this_process_boundary {
    use std::{fs, path::Path};

    const NAME: &str = concat!("This", "Process");

    /// Code without comments and with every string and char literal emptied.
    fn code(source: &str) -> String {
        let chars: Vec<char> = source.chars().collect();
        let mut code = String::new();
        let mut at = 0;
        while at < chars.len() {
            let rest = &chars[at..];
            if rest.starts_with(&['/', '/']) {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            } else if rest.starts_with(&['/', '*']) {
                let mut depth = 0;
                while at < chars.len() {
                    if chars[at..].starts_with(&['/', '*']) {
                        depth += 1;
                        at += 2;
                    } else if chars[at..].starts_with(&['*', '/']) {
                        depth -= 1;
                        at += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        at += 1;
                    }
                }
            } else if rest[0] == 'r'
                && !chars
                    .get(at.wrapping_sub(1))
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                && rest[1..].iter().take_while(|c| **c == '#').count() + 1 < rest.len()
                && rest[1 + rest[1..].iter().take_while(|c| **c == '#').count()] == '"'
            {
                let hashes = rest[1..].iter().take_while(|c| **c == '#').count();
                let close: Vec<char> = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes))
                    .collect();
                at += 2 + hashes;
                while at < chars.len() && !chars[at..].starts_with(&close) {
                    at += 1;
                }
                at += close.len();
                code.push_str("\"\"");
            } else if rest[0] == '"' {
                at += 1;
                while at < chars.len() && chars[at] != '"' {
                    at += if chars[at] == '\\' { 2 } else { 1 };
                }
                at += 1;
                code.push_str("\"\"");
            } else if rest[0] == '\'' && (rest.get(1) == Some(&'\\') || rest.get(2) == Some(&'\''))
            {
                at += 1;
                while at < chars.len() && chars[at] != '\'' {
                    at += if chars[at] == '\\' { 2 } else { 1 };
                }
                at += 1;
                code.push_str("''");
            } else {
                code.push(rest[0]);
                at += 1;
            }
        }
        code.split_whitespace().collect()
    }

    /// Where the name stands in `code`, as whole words.
    fn uses(code: &str) -> Vec<usize> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        code.match_indices(NAME)
            .map(|(at, _)| at)
            .filter(|at| !code[..*at].ends_with(word) && !code[at + NAME.len()..].starts_with(word))
            .collect()
    }

    /// The body of `fn main` in compacted code, as a byte range.
    fn main_body(code: &str) -> std::ops::Range<usize> {
        let start = code.find("fnmain()").expect("main.rs has fn main");
        let open = start + code[start..].find('{').unwrap();
        let mut depth = 0;
        for (offset, character) in code[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return open..open + offset;
                    }
                }
                _ => {}
            }
        }
        open..code.len()
    }

    fn files(directory: &Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    /// Each use of the name outside its definition and impl in
    /// `src/mux/home.rs` and the one construction in `fn main`.
    fn breaches(root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        for directory in ["src", "tests"] {
            files(&root.join(directory), &mut found);
        }
        found.sort();
        let mut breaches = Vec::new();
        for file in found {
            let relative = crate::mux::herdr::boundary::relative(&file, root);
            let code = code(&fs::read_to_string(&file).unwrap());
            let mut uses = uses(&code);
            match relative.as_str() {
                "src/mux/home.rs" => {
                    let after = |at: usize| &code[at + NAME.len()..];
                    uses.retain(|at| {
                        let definition =
                            code[..*at].ends_with("pubstruct") && after(*at).starts_with(';');
                        let implementation = code[..*at].ends_with("implInheritedfor")
                            && after(*at).starts_with('{');
                        !(definition || implementation)
                    });
                }
                "src/main.rs" => {
                    let body = main_body(&code);
                    let constructions: Vec<usize> = uses
                        .iter()
                        .copied()
                        .filter(|at| body.contains(at))
                        .collect();
                    if constructions.len() == 1 {
                        uses.retain(|at| !body.contains(at));
                    }
                }
                _ => {}
            }
            breaches.extend(uses.iter().map(|at| {
                let start = at.saturating_sub(40);
                format!(
                    "{relative}: …{}…",
                    &code[start..(*at + NAME.len() + 20).min(code.len())]
                )
            }));
        }
        breaches
    }

    #[test]
    fn only_fn_main_builds_this_process() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(breaches(root), Vec::<String>::new());
    }

    #[test]
    fn the_boundary_catches_a_library_or_test_that_names_it() {
        let root = std::env::temp_dir().join(format!("namedrop-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let definition = format!(
            "pub struct {NAME};\nimpl Inherited for {NAME} {{\n    fn var(&self) {{}}\n}}\n"
        );
        write("src/mux/home.rs", &definition);
        write(
            "src/main.rs",
            &format!(
                "fn main() {{\n    let inherited: &dyn Inherited = &namedrop::mux::home::{NAME};\n}}\n// {NAME}\nconst TEXT: &str = \"{NAME}\";\n"
            ),
        );
        write("tests/clean.rs", "fn a() {}\n");
        assert_eq!(breaches(&root), Vec::<String>::new());

        write(
            "src/agent_status.rs",
            &format!(
                "fn observing() {{ let home = crate::mux::home::resolve(&flags, &crate::mux::home::{NAME}); }}\n"
            ),
        );
        write(
            "tests/home_probe.rs",
            &format!("#[cfg(test)]\nmod tests {{\n    use namedrop::mux::home::{NAME};\n}}\n"),
        );
        write(
            "src/main.rs",
            &format!(
                "fn main() {{\n    let inherited: &dyn Inherited = &namedrop::mux::home::{NAME};\n}}\nfn other() {{ let _ = {NAME}; }}\n"
            ),
        );
        let breached = breaches(&root);
        assert_eq!(breached.len(), 3, "{breached:#?}");
        for file in ["src/agent_status.rs", "tests/home_probe.rs", "src/main.rs"] {
            assert!(
                breached.iter().any(|breach| breach.starts_with(file)),
                "{file}: {breached:#?}"
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }
}

/// Only `mux::home` and `locator` read where a process runs. Every other
/// production reader of the endpoint, space, or pane takes it from the home,
/// so a Rex block never reads a stale Herdr name and a Herdr pane never reads
/// a neutral one. `Locator` has no method that reads the environment, so the
/// compiler holds that form. This scan is a tripwire for a literal read of one
/// of the six names; it cannot see a name passed as a value, such as
/// `env::var(Locator::Pane.herdr_var())`, or a search of `env::vars()`.
mod identity_boundary {
    use std::{fs, path::Path};

    const READERS: [&str; 2] = ["mux/home.rs", "locator.rs"];
    /// Live peek's observer reads the socket live peek gave it, and live peek
    /// is refused on Rex.
    const EXEMPT: [(&str, &str); 1] = [(
        "dashboard/observer_guard.rs",
        "var_os(\"HERDR_SOCKET_PATH\"",
    )];

    /// Each read of a location name in compacted production code outside
    /// the readers, as `file: read`.
    fn breaches(src: &Path) -> Vec<String> {
        let mut reads = Vec::new();
        for name in [
            "HERDR_SOCKET_PATH",
            "HERDR_WORKSPACE_ID",
            "HERDR_PANE_ID",
            "NAMEDROP_ENDPOINT",
            "NAMEDROP_SPACE_ID",
            "NAMEDROP_PANE_ID",
        ] {
            reads.push(format!("var(\"{name}\""));
            reads.push(format!("var_os(\"{name}\""));
        }
        let mut breaches = Vec::new();
        for (file, text) in crate::daemon::tests::production_files(src) {
            if file != "mux/home.rs" {
                // Names in the daemon's scrub list remove identity. Every other
                // HC_TERMINAL_* name belongs at home, even a future variable
                // or one passed to an environment getter through a local name.
                let mut hc_text = text.clone();
                if file == "daemon.rs"
                    && let Some(start) = hc_text.find("constSCRUBBED:")
                    && let Some(end) = hc_text[start..].find("];")
                {
                    hc_text.replace_range(start..start + end + 2, "");
                }
                let mut indirect = false;
                for (start, _) in hc_text.match_indices("\"HC_TERMINAL_") {
                    let name = hc_text[start + 1..].split('"').next().unwrap();
                    let mut direct = false;
                    for read in [format!("var(\"{name}\""), format!("var_os(\"{name}\"")] {
                        if hc_text.contains(&read) {
                            breaches.push(format!("{file}: {read}"));
                            direct = true;
                        }
                    }
                    indirect |= !direct;
                }
                if indirect {
                    breaches.push(format!("{file}: HC_TERMINAL_* read through a variable"));
                }
            }
            if READERS.contains(&file.as_str()) {
                continue;
            }
            for read in &reads {
                if text.contains(read.as_str()) && !EXEMPT.contains(&(file.as_str(), read.as_str()))
                {
                    breaches.push(format!("{file}: {read}"));
                }
            }
        }
        breaches
    }

    #[test]
    fn only_the_home_and_the_locator_read_a_location_name() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert_eq!(breaches(&src), Vec::<String>::new());
    }

    #[test]
    fn the_boundary_catches_a_reader_and_skips_tests() {
        let root = std::env::temp_dir().join(format!("namedrop-identity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("mux/herdr")).unwrap();
        fs::create_dir_all(root.join("dashboard")).unwrap();
        let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
        write(
            "locator.rs",
            "fn a() { std::env::var_os(\"HERDR_PANE_ID\"); }",
        );
        write(
            "dashboard/observer_guard.rs",
            "fn a() { env::var_os(\"HERDR_SOCKET_PATH\"); }",
        );
        write(
            "mux/herdr/process.rs",
            "// env::var(\"HERDR_PANE_ID\")\nconst TEXT: &str = \"env::var(\\\"HERDR_PANE_ID\\\")\";\n#[cfg(test)]\nmod tests {\n    fn t() { let socket = env::var(\"HERDR_SOCKET_PATH\"); }\n}\n",
        );
        write(
            "mux/herdr/tests.rs",
            "fn t() { env::var(\"HERDR_SOCKET_PATH\"); }",
        );
        assert_eq!(breaches(&root), Vec::<String>::new());
        for (source, caught) in [
            (
                "fn a() { let pane = std::env::var(\"HERDR_PANE_ID\"); }",
                "planted.rs: var(\"HERDR_PANE_ID\"",
            ),
            (
                "fn a() { env::var_os(\n    \"NAMEDROP_ENDPOINT\",\n); }",
                "planted.rs: var_os(\"NAMEDROP_ENDPOINT\"",
            ),
            (
                "fn a() { env::var_os(\"HC_TERMINAL_ID\"); }",
                "planted.rs: var_os(\"HC_TERMINAL_ID\"",
            ),
            (
                "fn a() { env::var_os(\"HC_TERMINAL_SOCKET\"); }",
                "planted.rs: var_os(\"HC_TERMINAL_SOCKET\"",
            ),
            (
                "fn a() { let name = \"HC_TERMINAL_SOCKET\"; env::var_os(name); }",
                "planted.rs: HC_TERMINAL_* read through a variable",
            ),
            (
                "fn a(get: impl Fn(&str)) { for name in [\"HC_TERMINAL_FUTURE\"] { get(name); } }",
                "planted.rs: HC_TERMINAL_* read through a variable",
            ),
        ] {
            write("planted.rs", source);
            assert_eq!(breaches(&root), [caught], "{source}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}

/// A state directory holding `BLOCK`'s binding, whose agent is `agent`.
struct Bound(PathBuf);

impl Bound {
    fn agent(agent: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let state = std::env::temp_dir().join(format!(
            "nd-home-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let sessions = state.join("rex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join(format!("{}.json", BLOCK.strip_prefix("block:").unwrap())),
            serde_json::json!({
                "block": BLOCK, "endpoint": CANONICAL, "space": SESSION,
                "foreground": agent, "agent": agent, "runtime": "codex",
                "session": "codex-session", "bound_at_ms": 1,
            })
            .to_string(),
        )
        .unwrap();
        Self(state)
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Codex tool under its default sandbox: the Rex socket is denied, and
/// its ancestors, the Codex it runs under among them, still read.
fn sandboxed_tool() -> Scripted {
    Scripted::default()
        .in_block()
        .ancestors(&[120, 110, SERVER, 1])
        .peer(REX, Err(libc::EPERM))
}

fn deferred() -> Home {
    Home::RexDeferred(Deferral {
        endpoint: Endpoint::parse(CANONICAL),
        space: SpaceId::new(SESSION),
        pane: PaneId::new(BLOCK),
    })
}

#[test]
fn a_denied_socket_defers_to_the_block_its_binding_proves() {
    let bound = Bound::agent("110@5000");
    let flag = Flags {
        plugin_state: Some(&bound.0),
        ..Flags::default()
    };
    assert_eq!(
        resolve(&flag, &sandboxed_tool().started(110, 5000)),
        Ok(deferred())
    );
    let named = sandboxed_tool()
        .started(110, 5000)
        .var("NAMEDROP_STATE_DIR", bound.0.to_str().unwrap());
    assert_eq!(
        resolved(&named),
        Ok(deferred()),
        "a Rex home's state directory holds the binding too"
    );
    assert_eq!(
        deferred().location(&named),
        None,
        "a deferral is no place to record a turn"
    );
}

/// `--plugin-state` names the state directory a sandboxed command reads,
/// ahead of the one its Rex home would name.
#[test]
fn a_plugin_state_flag_is_read_before_the_homes_state_directory() {
    let proving = Bound::agent("110@5000");
    let other = Bound::agent("130@5000");
    for (flag, named, defers) in [(&proving, &other, true), (&other, &proving, false)] {
        let flags = Flags {
            plugin_state: Some(&flag.0),
            ..Flags::default()
        };
        let process = sandboxed_tool()
            .started(110, 5000)
            .started(130, 5000)
            .var("NAMEDROP_STATE_DIR", named.0.to_str().unwrap());
        assert_eq!(
            resolve(&flags, &process).is_ok(),
            defers,
            "{}",
            flag.0.display()
        );
    }
}

#[test]
fn a_binding_that_does_not_prove_the_denied_caller_is_an_error() {
    let not_an_ancestor = Bound::agent("130@5000");
    let restarted = Bound::agent("110@4000");
    for (bound, process) in [
        (&not_an_ancestor, sandboxed_tool().started(130, 5000)),
        (&restarted, sandboxed_tool().started(110, 5000)),
        (&restarted, sandboxed_tool()),
    ] {
        let flags = Flags {
            plugin_state: Some(&bound.0),
            ..Flags::default()
        };
        let refused = resolve(&flags, &process).unwrap_err();
        assert!(
            refused.starts_with("the agent's sandbox denies the Rex socket")
                && refused.contains("is not an ancestor of this process"),
            "{refused}"
        );
    }
}

/// Rex 0.1.0-preview.22 and earlier also set `REX_SESSION`. The server's
/// answer names the session, so a stale or foreign value changes nothing.
#[test]
fn the_server_names_the_session_and_an_inherited_rex_session_is_ignored() {
    assert_eq!(resolved(&plain_block()), Ok(rex_place()));
    assert_eq!(
        resolved(&plain_block().var("REX_SESSION", "session:stale")),
        Ok(rex_place())
    );
}

fn hc_process(ancestors: &[u32]) -> Scripted {
    let mut process = Scripted::default()
        .var("HC_TERMINAL_ID", "t7")
        .var("HC_TERMINAL_SOCKET", "/tmp/hc.sock")
        .ancestors(ancestors)
        .peer("/tmp/hc.sock", Ok(400));
    process.hc_claimed = Some(Ok(HcClaimed {
        endpoint: Endpoint::parse("hc:core-id"),
        space: Some(SpaceId::new("sp1")),
        pane: PaneId::new("t7"),
        server: 400,
        child: 110,
    }));
    process
}

#[test]
fn hc_socket_resolution_reads_the_inherited_environment_at_home() {
    let (terminal, configured) = if cfg!(windows) {
        (r"\\.\pipe\terminal.sock", r"\\.\pipe\configured.sock")
    } else {
        ("/tmp/terminal.sock", "/tmp/configured.sock")
    };
    let process = Scripted::default()
        .var("HC_TERMINAL_SOCKET", terminal)
        .var("HC_SOCKET", configured);
    assert_eq!(hc_socket(&process).unwrap(), Path::new(terminal));
    let process = process.var("HC_TERMINAL_SOCKET", "");
    assert_eq!(hc_socket(&process).unwrap(), Path::new(configured));
}

#[test]
fn hc_identity_timeout_has_a_short_default_and_a_bounded_override() {
    use std::time::Duration;
    for (value, milliseconds) in [
        ("", 250),
        ("invalid", 250),
        ("0", 250),
        ("40", 40),
        ("60001", 60_000),
        ("18446744073709551615", 60_000),
    ] {
        assert_eq!(
            hc_identity_timeout(&Scripted::default().var("NAMEDROP_HC_TIMEOUT_MS", value)),
            Duration::from_millis(milliseconds)
        );
    }
}

#[test]
fn hc_nearest_server_wins_in_nested_hosts() {
    let expected = Home::Hc(Place {
        endpoint: Endpoint::parse("hc:core-id"),
        space: Some(SpaceId::new("sp1")),
        pane: Some(PaneId::new("t7")),
        caller: None,
    });
    let herdr = hc_process(&[110, 400, HERDR_SERVER, 1])
        .var("HERDR_WORKSPACE_ID", "outer")
        .var("HERDR_SOCKET_PATH", HERDR)
        .peer(HERDR, Ok(HERDR_SERVER));
    assert_eq!(resolved(&herdr), Ok(expected.clone()));
    let mut inner_herdr = hc_process(&[110, HERDR_SERVER, 120, 400, 1])
        .var("HERDR_WORKSPACE_ID", "inner")
        .var("HERDR_SOCKET_PATH", HERDR)
        .peer(HERDR, Ok(HERDR_SERVER));
    inner_herdr
        .hc_claimed
        .as_mut()
        .unwrap()
        .as_mut()
        .unwrap()
        .child = 120;
    assert_eq!(resolved(&inner_herdr), Ok(Home::Herdr));

    let rex = hc_process(&[110, 400, SERVER, 1])
        .in_block()
        .peer(REX, Ok(SERVER));
    assert_eq!(resolved(&rex), Ok(expected));
    let mut inner_rex = hc_process(&[110, SERVER, 120, 400, 1])
        .in_block()
        .peer(REX, Ok(SERVER))
        .child(SERVER, 110);
    inner_rex
        .hc_claimed
        .as_mut()
        .unwrap()
        .as_mut()
        .unwrap()
        .child = 120;
    assert_eq!(
        resolved(&inner_rex),
        Ok(rex_place_under(&[110, SERVER, 120, 400, 1]))
    );
}

#[test]
fn hc_home_survives_core_restart_under_a_separate_holder() {
    for core in [400, 401] {
        let mut process = hc_process(&[120, 110, 85351, 1]).peer("/tmp/hc.sock", Ok(core));
        process
            .hc_claimed
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .server = core;
        let home = resolved(&process).unwrap();
        assert_eq!(
            home.location(&process).unwrap().pane,
            Some(PaneId::new("t7"))
        );
        assert_eq!(
            home.location(&process).unwrap().endpoint,
            Some(Endpoint::parse("hc:core-id"))
        );
    }
    let process = hc_process(&[85351, 1]).id(110);
    assert!(
        matches!(resolved(&process), Ok(Home::Hc(_))),
        "an exec may replace the program itself"
    );
}

#[test]
fn hc_cannot_hide_an_uncertain_rex_probe() {
    for errno in [
        libc::ECONNREFUSED,
        libc::ETIMEDOUT,
        libc::EACCES,
        libc::EPERM,
    ] {
        let mut process = hc_process(&[110, SERVER, 400, 1])
            .in_block()
            .peer(REX, Err(errno));
        let with_hc = resolved(&process);
        process.vars.remove("HC_TERMINAL_ID");
        let without_hc = resolved(&process);
        assert!(without_hc.is_err());
        assert_eq!(with_hc, without_hc, "errno {errno}");
    }
    let process = hc_process(&[110, 400, 1])
        .in_block()
        .var("REX_SERVER", "https://remote");
    assert!(resolved(&process).unwrap_err().contains("cannot find"));
}

#[test]
fn stale_hc_identity_falls_through_to_the_inherited_host() {
    for herdr in [false, true] {
        for stale in ["peer", "program", "terminal", "not-live"] {
            let mut process = hc_process(&[110, SERVER, HERDR_SERVER, 400, 1])
                .in_block()
                .peer(REX, Ok(SERVER))
                .child(SERVER, 110);
            if herdr {
                process.vars.remove("REX_BLOCK");
                process = process
                    .var("HERDR_PANE_ID", "w:p")
                    .var("HERDR_SOCKET_PATH", HERDR)
                    .peer(HERDR, Ok(HERDR_SERVER));
            }
            match stale {
                "peer" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::ENOENT));
                }
                "program" => {
                    process.hc_claimed.as_mut().unwrap().as_mut().unwrap().child = 999;
                }
                "terminal" | "not-live" => {
                    process.hc_claimed = Some(Err(HcIdentityFailure::Disproved(stale.into())));
                }
                _ => unreachable!(),
            }
            let with_hc = resolved(&process);
            process.vars.remove("HC_TERMINAL_ID");
            assert_eq!(with_hc, resolved(&process), "{herdr} {stale}");
        }
    }
    // A Rex claim with no usable local socket still takes Rex's original refusal path.
    let process = hc_process(&[110, SERVER, 1])
        .in_block()
        .var("REX_SERVER", "https://remote");
    assert!(resolved(&process).unwrap_err().contains("cannot find"));
}

#[test]
fn hc_terminal_id_without_socket_preserves_rex_and_herdr_homes() {
    let rex = plain_block().var("HC_TERMINAL_ID", "t7");
    assert_eq!(resolved(&rex), Ok(rex_place()));
    let herdr = Scripted::default()
        .var("HC_TERMINAL_ID", "t7")
        .var("HERDR_PANE_ID", "w:p");
    assert_eq!(resolved(&herdr), Ok(Home::Herdr));
}

#[test]
fn hc_status_pid_must_match_the_socket_peer() {
    let mut process = hc_process(&[110, 400, 1]);
    process
        .hc_claimed
        .as_mut()
        .unwrap()
        .as_mut()
        .unwrap()
        .server = 401;
    assert!(
        resolved(&process)
            .unwrap_err()
            .contains("changed during identity verification")
    );
}

#[test]
fn hc_explicit_endpoint_and_neutral_names_preserve_location() {
    let flags = Flags {
        endpoint: Some("hc:core-id"),
        space: Some("sp2"),
        pane: Some("t8"),
        ..Flags::default()
    };
    let home = resolve(&flags, &Scripted::default()).unwrap();
    assert!(match home.kind() {
        MuxKind::Hc => true,
        MuxKind::Herdr | MuxKind::Rex => false,
    });
    assert_eq!(
        home.location(&Scripted::default()).unwrap().pane,
        Some(PaneId::new("t8"))
    );
    let neutral = Scripted::default()
        .var("NAMEDROP_ENDPOINT", "hc:core-id")
        .var("NAMEDROP_SPACE_ID", "sp2")
        .var("NAMEDROP_PANE_ID", "t8");
    assert_eq!(resolved(&neutral).unwrap(), home);
}

#[test]
fn hc_claim_must_run_this_process() {
    let mut process = hc_process(&[110, 400, 1]);
    process.hc_claimed.as_mut().unwrap().as_mut().unwrap().child = 999;
    assert!(
        resolved(&process)
            .unwrap_err()
            .contains("does not run this process")
    );
}

#[cfg(unix)]
fn hc_wire_identity(address: &str) -> Result<HcClaimed, HcIdentityFailure> {
    hc_wire_reply(
        serde_json::json!({"result":{"address":address,"state":"live","labels":{"herdr.space":"sp-wire"},"cwd":"/tmp","created_ms":1,"pid":110,"rows":24}}),
    )
}

#[cfg(unix)]
fn hc_wire_reply(terminal_reply: serde_json::Value) -> Result<HcClaimed, HcIdentityFailure> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    let directory = Bound::agent("110@1");
    let socket = directory.0.join("hc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        for (method, result) in [
            (
                "server.status",
                serde_json::json!({"result":{"core":{"id":"core-wire"},"pid":std::process::id()}}),
            ),
            ("terminal.get", terminal_reply),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            assert!(request["params"].get("caller").is_none());
            if method == "terminal.get" {
                assert_eq!(request["params"]["terminal"], "t7");
            }
            let mut reply = result;
            reply["jsonrpc"] = "2.0".into();
            reply["id"] = request["id"].clone();
            writeln!(stream, "{reply}").unwrap();
            let _ = stream.read(&mut [0]);
        }
    });
    let identity = hc_identity(&socket, "t7", &Scripted::default());
    server.join().unwrap();
    identity
}

#[test]
#[cfg(unix)]
fn hc_identity_is_assembled_at_home_boundary_from_typed_wire() {
    let identity = hc_wire_identity("t7").unwrap();
    assert_eq!(
        identity,
        HcClaimed {
            endpoint: Endpoint::parse("hc:core-wire"),
            space: Some(SpaceId::new("sp-wire")),
            pane: PaneId::new("t7"),
            server: std::process::id(),
            child: 110
        }
    );
}

#[test]
#[cfg(unix)]
fn hc_identity_checks_the_address_returned_by_the_core() {
    for address in ["m/t7", "invalid"] {
        assert!(
            hc_wire_identity(address)
                .unwrap_err()
                .to_string()
                .contains("local Herdr app terminal address")
        );
    }
}

#[test]
#[cfg(unix)]
fn hc_remote_identity_is_refused_before_connecting() {
    let error = hc_identity(
        Path::new("/nonexistent/hc.sock"),
        "remote/t7",
        &Scripted::default(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("local Herdr app terminal address"),
        "{error}"
    );
}

#[test]
fn hc_action_resolves_an_explicit_terminal_outside_its_process() {
    let socket = if cfg!(windows) {
        r"\\.\pipe\hc.sock"
    } else {
        "/tmp/hc.sock"
    };
    let mut process = Scripted::default().var("HC_SOCKET", socket);
    process.hc_claimed = Some(Ok(HcClaimed {
        endpoint: Endpoint::parse("hc:core-id"),
        space: Some(SpaceId::new("sp1")),
        pane: PaneId::new("t7"),
        server: 400,
        child: 110,
    }));
    let flags = Flags {
        pane: Some("t9"),
        ..Flags::default()
    };
    let place = hc_action_place(&flags, &process, "t7").unwrap();
    assert_eq!(place.endpoint, Endpoint::parse("hc:core-id"));
    assert_eq!(place.space, Some(SpaceId::new("sp1")));
    assert_eq!(place.pane, Some(PaneId::new("t7")));
    assert!(process.probed().is_empty());
    for flags in [
        Flags {
            endpoint: Some("hc:other"),
            ..Flags::default()
        },
        Flags {
            endpoint: Some("rex:/tmp/rex.sock"),
            ..Flags::default()
        },
        Flags {
            space: Some("other"),
            ..Flags::default()
        },
    ] {
        assert!(hc_action_place(&flags, &process, "t7").is_err());
    }
    assert_eq!(
        hc_action_place(
            &Flags {
                endpoint: Some(if cfg!(windows) {
                    r"hc:\\.\pipe\hc.sock"
                } else {
                    "hc:/tmp/hc.sock"
                }),
                space: Some("sp1"),
                ..Flags::default()
            },
            &Scripted {
                hc_claimed: process.hc_claimed.clone(),
                ..Scripted::default()
            },
            "t7"
        )
        .unwrap(),
        place
    );
    assert!(
        hc_action_place(&Flags::default(), &Scripted::default(), "m/t7")
            .unwrap_err()
            .contains("local Herdr app terminal address")
    );
}

#[test]
fn hc_doubt_with_leaked_outer_names_is_an_error() {
    for herdr in [false, true] {
        for failure in [
            "timeout",
            "refused",
            "would-block",
            "transport",
            "permission",
            "malformed",
            "identity-timeout",
        ] {
            let mut process = hc_process(&[120, 110, SERVER, HERDR_SERVER, 1])
                .in_block()
                .peer(REX, Ok(SERVER))
                .child(SERVER, 110);
            if herdr {
                process.vars.remove("REX_BLOCK");
                process = process
                    .var("HERDR_PANE_ID", "w:p")
                    .var("HERDR_SOCKET_PATH", HERDR)
                    .peer(HERDR, Ok(HERDR_SERVER));
            }
            match failure {
                "timeout" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::ETIMEDOUT));
                }
                "refused" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::ECONNREFUSED));
                }
                "would-block" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::EAGAIN));
                }
                "transport" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::ECONNRESET));
                }
                "permission" => {
                    process
                        .peers
                        .insert("/tmp/hc.sock".into(), Err(libc::EACCES));
                }
                "malformed" => {
                    process.hc_claimed = Some(Err("Invalid Herdr app RPC envelope".into()));
                }
                "identity-timeout" => {
                    process.hc_claimed = Some(Err("Herdr app RPC timed out".into()));
                }
                _ => unreachable!(),
            }
            let result = resolved(&process);
            assert!(result.is_err(), "{herdr} {failure} resolved as {result:?}");
        }
    }
}

#[test]
fn hc_nesting_compares_adjacent_and_same_pid_hosts() {
    for herdr in [false, true] {
        for (chain, hc_wins) in [
            (vec![120, 500, 110, 85351, 1], false),
            (vec![120, 110, 85351, 1], false),
            (vec![120, 110, 500, 85351, 1], true),
        ] {
            let host = if chain.contains(&500) { 500 } else { 110 };
            let mut process = hc_process(&chain);
            if herdr {
                process = process
                    .var("HERDR_PANE_ID", "w:p")
                    .var("HERDR_SOCKET_PATH", HERDR)
                    .peer(HERDR, Ok(host));
            } else {
                process = process.in_block().peer(REX, Ok(host)).child(host, 120);
            }
            let home = resolved(&process).unwrap();
            let expected = if hc_wins {
                Home::Hc(Place {
                    endpoint: Endpoint::parse("hc:core-id"),
                    space: Some(SpaceId::new("sp1")),
                    pane: Some(PaneId::new("t7")),
                    caller: None,
                })
            } else if herdr {
                Home::Herdr
            } else {
                rex_place_under(&chain)
            };
            assert_eq!(home, expected, "{herdr} {chain:?}");
        }
    }
}

#[test]
fn hc_resolution_reuses_the_first_uncertain_rex_probe() {
    let process = hc_process(&[120, 110, SERVER, 1])
        .in_block()
        .peer(REX, Ok(SERVER))
        .child(SERVER, 110);
    process
        .peer_replies
        .lock()
        .unwrap()
        .insert(REX.into(), [Err(libc::ETIMEDOUT), Ok(SERVER)].into());
    let result = resolved(&process);
    assert!(result.is_err(), "transient doubt resolved as {result:?}");
    assert_eq!(
        process
            .probed()
            .iter()
            .filter(|path| path.as_path() == Path::new(REX))
            .count(),
        1
    );
}

#[test]
fn hc_missing_inherited_socket_names_the_variable_and_path() {
    let process = hc_process(&[110, 400, 1]).peer("/tmp/hc.sock", Err(libc::ENOENT));
    let error = resolved(&process).unwrap_err();
    assert!(
        error.contains("HC_TERMINAL_SOCKET") && error.contains("/tmp/hc.sock"),
        "{error}"
    );
}

#[test]
#[cfg(unix)]
fn hc_wire_disproof_and_doubt_remain_distinct_with_outer_names() {
    use serde_json::json;
    for (reply, disproved) in [
        (
            json!({"error":{"code":123,"message":"timeout","data":{"kind":"not_found"}}}),
            true,
        ),
        (
            json!({"error":{"code":123,"message":"timeout","data":{"kind":"finished"}}}),
            true,
        ),
        (
            json!({"result":{"address":"t7","state":"finished","labels":{},"cwd":"/tmp","created_ms":1,"pid":110,"rows":24}}),
            true,
        ),
        (
            json!({"error":{"code":123,"message":"not found","data":{"kind":"timeout"}}}),
            false,
        ),
        (json!({"result":{"address":"t7"}}), false),
    ] {
        let identity = hc_wire_reply(reply.clone());
        assert_eq!(
            matches!(identity, Err(HcIdentityFailure::Disproved(_))),
            disproved,
            "{reply}"
        );
        for herdr in [false, true] {
            let mut process = hc_process(&[120, 110, SERVER, HERDR_SERVER, 1])
                .in_block()
                .peer(REX, Ok(SERVER))
                .child(SERVER, 110);
            if herdr {
                process.vars.remove("REX_BLOCK");
                process = process
                    .var("HERDR_PANE_ID", "w:p")
                    .var("HERDR_SOCKET_PATH", HERDR)
                    .peer(HERDR, Ok(HERDR_SERVER));
            }
            process.hc_claimed = Some(identity.clone());
            let with_hc = resolved(&process);
            if disproved {
                process.vars.remove("HC_TERMINAL_ID");
                assert_eq!(with_hc, resolved(&process), "{herdr} {reply}");
            } else {
                assert!(with_hc.is_err(), "{herdr} {reply} resolved as {with_hc:?}");
            }
        }
    }
}

#[test]
fn socket_activation_ranks_the_rex_responder_instead_of_the_listener() {
    let ancestors = [110, SERVER, HERDR_SERVER, 42, 1];
    let mut process = plain_block()
        .ancestors(&ancestors)
        .peer(REX, Ok(42))
        .var("HERDR_SOCKET_PATH", HERDR)
        .peer(HERDR, Ok(HERDR_SERVER));
    process.rex_responder = Some(SERVER);
    assert_eq!(resolved(&process), Ok(rex_place_under(&ancestors)));
    process.rex_responder = Some(42);
    assert_eq!(resolved(&process), Ok(Home::Herdr));
}
