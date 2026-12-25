use namedrop::{
    locator,
    mux::{self, Budget, Endpoint, MuxError, MuxKind, home},
};
use std::{ffi::OsString, path::Path, sync::Arc};

#[test]
fn missing_hc_socket_is_unavailable_without_starting_a_core() {
    let error = match mux::connect(
        Path::new("/unused"),
        &Endpoint::parse("hc:/nonexistent-namedrop-hc.sock"),
        Budget::ADAPTER_DEFAULT,
        Arc::default(),
    ) {
        Ok(mux) => mux.survey(mux::Scope::All, mux::Depth::Spaces).unwrap_err(),
        Err(error) => error,
    };
    assert!(matches!(error, MuxError::Unavailable(_)));
}

#[test]
fn hc_uses_neutral_names_and_the_standalone_state_default() {
    assert_eq!(locator::Name::of(MuxKind::Hc), locator::Name::Neutral);
    let root = std::env::temp_dir().join(format!("nd-hc-room-{}", std::process::id()));
    let lookup = |name: &str| match name {
        "HOME" => Some(root.join("home").into_os_string()),
        "XDG_STATE_HOME" => Some(root.join("state").into_os_string()),
        "HERDR_PLUGIN_STATE_DIR" => Some(OsString::from("/must/not/read")),
        _ => None,
    };
    assert_eq!(
        locator::state_directory(None, MuxKind::Hc, lookup),
        Some(root.join("state/namedrop"))
    );
    assert_eq!(
        locator::state_directory(Some("/flag".into()), MuxKind::Hc, lookup),
        Some("/flag".into())
    );
}

#[test]
fn hc_words_are_selected_without_changing_other_hosts() {
    assert_eq!(MuxKind::Herdr.text("herdr", "rex", "app"), "herdr");
    assert_eq!(MuxKind::Rex.text("herdr", "rex", "app"), "rex");
    assert_eq!(MuxKind::Hc.text("herdr", "rex", "app"), "app");
    assert_eq!(MuxKind::Hc.title(), "Herdr app");
    assert_eq!(MuxKind::Hc.word(), "hc");
    assert_eq!(
        MuxKind::Hc.authored_error("Namedrop is not activated for this space".into()),
        "Namedrop is not activated for this Herdr app space"
    );
    assert_eq!(
        MuxKind::Hc.authored_error("user Rex session text".into()),
        "user Rex session text"
    );
}

#[test]
fn hc_home_accepts_flags_and_neutral_environment() {
    struct AppEnvironment;
    impl home::Inherited for AppEnvironment {
        fn id(&self) -> u32 {
            1
        }
        fn ancestors(&self) -> Vec<u32> {
            Vec::new()
        }
        fn peer(&self, _: &Path) -> std::io::Result<u32> {
            Err(std::io::ErrorKind::NotFound.into())
        }
        fn claimed(&self, _: &Path, _: &str) -> Result<home::Claimed, String> {
            Err("unused".into())
        }
        fn incarnation(&self, _: u32) -> Option<String> {
            None
        }

        fn var(&self, name: &str) -> Option<OsString> {
            (name == "NAMEDROP_ENDPOINT").then(|| "hc:/unused.sock".into())
        }
    }
    for flags in [
        home::Flags::default(),
        home::Flags {
            endpoint: Some("hc:/unused.sock"),
            ..Default::default()
        },
    ] {
        let resolved = home::resolve(&flags, &AppEnvironment).unwrap();
        let home::Home::Hc(place) = resolved else {
            panic!("expected hc home")
        };
        assert_eq!(place.endpoint, Endpoint::parse("hc:/unused.sock"));
    }
}

#[test]
fn hc_daemons_scrub_the_inherited_terminal_and_keep_only_their_scope() {
    use namedrop::{
        SpaceId,
        daemon::{self, Scope, Starter},
    };
    let endpoint = Endpoint::parse("hc:/scratch/core.sock");
    let space = SpaceId::new("app-space");
    let command = daemon::command(
        Path::new("/unused"),
        Scope::Space(&endpoint, &space),
        Starter::Caller,
    );
    let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
    for key in [
        "HC_TERMINAL_ID",
        "HC_TERMINAL_SOCKET",
        "HC_SCOPE",
        "HC_SESSION",
        "HERDR_SOCKET_PATH",
        "HERDR_WORKSPACE_ID",
        "HERDR_PANE_ID",
        "NAMEDROP_PANE_ID",
    ] {
        assert_eq!(env.get(std::ffi::OsStr::new(key)), Some(&None), "{key}");
    }
    for (key, value) in [
        ("NAMEDROP_ENDPOINT", "hc:/scratch/core.sock"),
        ("NAMEDROP_SPACE_ID", "app-space"),
    ] {
        assert_eq!(
            env.get(std::ffi::OsStr::new(key)),
            Some(&Some(std::ffi::OsStr::new(value)))
        );
    }
}
