use super::*;

fn paint(text: &str) -> Vec<u8> {
    format!("\x18\x1b[!p\x1b[H\x1b[2J{text}\x1b[?9001l").into_bytes()
}

#[test]
fn recorded_core_paint_preserves_placeholder_style_and_rows() {
    let record: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/observe.jsonl")).unwrap();
    let bytes = record["msg"]["paint"].as_str().unwrap().as_bytes();
    let rows = decode(bytes).unwrap().unwrap();
    assert!(rows.starts_with("Transcript\x1b[0m\n\x1b[0m\n› "));
    assert!(rows.contains("\x1b[2mAsk Codex to do anything\x1b[0m\n\x1b[0m\n"));
    assert!(rows.contains("GPT test · warnings"));
    for prefix in 0..bytes.len() {
        assert!(
            decode(&bytes[..prefix]).unwrap().is_none(),
            "prefix {prefix}"
        );
    }
}

#[test]
fn styled_and_identical_unstyled_text_remain_distinct() {
    let styled = decode(&paint("› \x1b[2mAsk Codex to do anything\x1b[0m\r\n\r\n"))
        .unwrap()
        .unwrap();
    let typed = decode(&paint("› Ask Codex to do anything\r\n\r\n"))
        .unwrap()
        .unwrap();
    assert!(styled.contains("\x1b[2m"));
    assert!(!typed.contains("\x1b[2m"));
}

#[test]
fn malformed_titles_cannot_complete_a_partial_paint() {
    let bytes = b"\x18\x1b[!p\x1b]2;fake \x1b[?9001l\x07text";
    assert!(decode(bytes).is_err());
    let mut complete = bytes.to_vec();
    complete.extend(b"\x1b[?9001l");
    assert!(decode(&complete).is_err());
}

#[test]
fn cursor_positions_and_alternate_screen_do_not_join_hidden_drafts() {
    let rows = decode(&paint(
        "hidden\x1b[?1049h\x1b[H› \x1b[2mHint\x1b[0m\r\n\r\n\x1b[4;3Htail\x1b[1;3H",
    ))
    .unwrap()
    .unwrap();
    assert!(!rows.contains("hidden"));
    assert!(rows.contains("\n  tail"));
    assert!(rows.contains("\x1b[2mHint"));
}

#[test]
fn malformed_or_unhandled_paints_fail_closed() {
    for body in ["\x1b[1A", "\x1b[99999;1H", "\x1b[2;1;4H", "\t", "\x1b[8P"] {
        assert!(decode(&paint(body)).is_err(), "{body:?}");
    }
    assert!(decode(b"unstyled\x1b[?9001l").is_err());
}

#[test]
fn unicode_and_cursor_gaps_preserve_the_screen() {
    let rows = decode(&paint("› 請e\u{301}\x1b[1;9Hend")).unwrap().unwrap();
    assert_eq!(rows, "› 請e\u{301}   end\x1b[0m\n");
}

#[test]
fn clearing_scrollback_does_not_erase_visible_draft() {
    let rows = decode(&paint("› my draft\x1b[3J")).unwrap().unwrap();
    assert_eq!(rows, "› my draft\x1b[0m\n");
}

#[test]
fn keyboard_protocol_setting_does_not_change_cells_or_style() {
    let text = "› \x1b[2mAsk Codex to do anything\x1b[0m\r\n\r\n";
    let expected = decode(&paint(text)).unwrap().unwrap();
    for body in [
        format!("{text}\x1b[>4;2m"),
        "› \x1b[2mAsk \x1b[>4;2mCodex to do anything\x1b[0m\r\n\r\n".into(),
    ] {
        assert_eq!(decode(&paint(&body)).unwrap().unwrap(), expected);
    }
    let draft = "› my unsent draft\r\n\r\n";
    assert_eq!(
        decode(&paint(&format!("{draft}\x1b[>4;2m")))
            .unwrap()
            .unwrap(),
        decode(&paint(draft)).unwrap().unwrap()
    );
}

#[test]
fn unknown_or_malformed_keyboard_controls_fail_closed() {
    for parameters in [">4", ">4;", ">4;0", ">4;1", ">4;3", ">4;2;0", ">5;2"] {
        assert!(decode(&paint(&format!("› draft\x1b[{parameters}m"))).is_err());
    }
}

#[test]
fn restored_claude_keyboard_setting_is_nonvisual() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/claude-shutdown.json")).unwrap();
    let paint = fixture["paint"].as_str().unwrap();
    assert!(paint.contains("\x1b[>4;2m"));
    let decoded = decode(paint.as_bytes()).unwrap().unwrap();
    let without_keyboard = paint.replace("\x1b[>4;2m", "");
    assert_eq!(
        decoded,
        decode(without_keyboard.as_bytes()).unwrap().unwrap()
    );
    assert!(decoded.contains("❯\u{a0}zsh: warning: 1 jobs SIGHUPed"));
}

#[test]
fn recorded_composers_keep_original_dimensions_and_visual_cells() {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/composers.json")).unwrap();
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../experimental/hc/research/hc-0.1.23.openrpc.json"
    ))
    .unwrap();
    let attach = schema["methods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|method| method["name"] == "terminal.attach")
        .unwrap();
    let observe = attach["params"]
        .as_array()
        .unwrap()
        .iter()
        .find(|param| param["name"] == "observe")
        .unwrap();
    assert_eq!(observe["description"], "Watch only: never type or resize.");
    for fixture in fixtures["cases"].as_array().unwrap() {
        let observer = &fixture["observer"];
        assert_eq!(observer["request"]["cols"], 80);
        assert_eq!(observer["request"]["rows"], 24);
        assert_eq!(observer["request"]["observe"], true);
        assert!(observer["request"].get("caller").is_none());
        for key in ["before_size", "attached_size", "after_size"] {
            assert_eq!(observer[key], serde_json::json!([120, 40]));
        }
        let paint = fixture["paint"].as_str().unwrap();
        let decoded = decode(paint.as_bytes()).unwrap().unwrap();
        assert_eq!(
            crate::delivery::prompt_cells_for_test(&decoded),
            crate::delivery::prompt_cells_for_test(fixture["reference_ansi"].as_str().unwrap()),
            "{} differs from its Herdr styled read",
            fixture["name"]
        );
        let without_keyboard = paint.replace("\x1b[>4;2m", "");
        assert_ne!(paint, without_keyboard);
        assert_eq!(
            decode(paint.as_bytes()).unwrap(),
            decode(without_keyboard.as_bytes()).unwrap()
        );
    }
}

#[test]
fn osc_escape_before_bell_does_not_swallow_a_draft() {
    let bytes = paint("\x1b]2;t\x1b\x07› draft\r\n\r\n\x1b]2;u\x07");
    assert_eq!(
        decode(&bytes).unwrap(),
        decode(&paint("› draft\r\n\r\n")).unwrap()
    );
    for prefix in 0..bytes.len() {
        assert!(
            decode(&bytes[..prefix]).unwrap().is_none(),
            "prefix {prefix}"
        );
    }
}

#[test]
fn osc_bare_escape_cannot_swallow_a_draft() {
    let bytes = paint("\x1b]2;t\x1b7 › my draft\r\n\r\n  GPT\x1b]7;file:///x\x1b\\");
    let result = decode(&bytes);
    assert!(result.is_err(), "bare OSC escape decoded as {result:?}");
}

#[test]
fn osc_bare_escape_fails_closed_before_paint_is_complete() {
    let prefix = b"\x18\x1b[!p\x1b]2;t\x1b";
    assert!(decode(prefix).unwrap().is_none());
    for next in ["7", "[", "]", "\x1b", "é"] {
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(next.as_bytes());
        let result = decode(&bytes);
        assert!(result.is_err(), "OSC escape before {next:?}: {result:?}");
    }
}

#[test]
fn formatter_replay_suffixes_preserve_cells() {
    let text = "› \x1b[2mHint\x1b[0m\r\n\r\n";
    let expected = decode(&paint(text)).unwrap();
    for control in [
        "\x1b[2;20r",
        "\x1b[3;70s",
        "\x1b[2h",
        "\x1b[4h",
        "\x1b[12l",
        "\x1b[20h",
        "\x1b[1\"q",
        "\x1b[=31;1u",
        "\x1b[6 q",
        "\x1b(B",
        "\x1b)A",
        "\x1b*0",
        "\x1b+B",
        "\x0e",
        "\x1bn",
        "\x1bo",
        "\x1b~",
        "\x1b|",
    ] {
        assert_eq!(
            decode(&paint(&format!("{text}{control}"))).unwrap(),
            expected,
            "{control:?}"
        );
    }
}

#[test]
fn known_noncell_controls_allow_later_text() {
    for control in [
        "\x1b[4h",
        "\x1b[20h",
        "\x1b[2h",
        "\x1b[12l",
        "\x1b[?1000h",
        "\x1b[?2004h",
        "\x1b[1\"q",
        "\x1b[=31;1u",
        "\x1b[6 q",
    ] {
        assert_eq!(
            decode(&paint(&format!("{control}› draft"))).unwrap(),
            decode(&paint("› draft")).unwrap(),
            "{control:?}"
        );
    }
}

#[test]
fn unknown_replay_controls_and_state_affecting_later_cells_fail_closed() {
    for body in [
        "\x1b[?9999h",
        "\x1b[?25;9999l",
        "\x1b[999h",
        "\x1b[=999;1u",
        "\x1b[=1;2u",
        "\x1b[99 q",
        "\x1b[99\"q",
        "\x1b[2;1r",
        "\x1b[1;99999s",
        "\x1b(Z",
        "\x1b[?3h",
        "abc\x1b[H\x1b[4hX",
        "\x1b[?6h› draft",
        "\x1b[2;20r› draft",
        "\x1b[3;70s› draft",
        "\x1b(0› draft",
        "\x1b)A\x0e#",
        "\x1bntext",
        "\x1b[?2027htext",
    ] {
        assert!(decode(&paint(body)).is_err(), "{body:?}");
    }
}

#[test]
fn alternate_screen_reset_clears_trailing_replay_state() {
    assert_eq!(
        decode(&paint(
            "hidden\x1b[2;20r\x1b(0\x1b[?1049h\x1b[!p\x1b[H› draft"
        ))
        .unwrap(),
        decode(&paint("› draft")).unwrap()
    );
}

#[test]
fn formatter_insert_mode_allows_pending_wrap_cell_reprint() {
    assert_eq!(
        decode(&paint("\x1b[4h› draft\x1b[1;7Ht")).unwrap(),
        decode(&paint("› draft")).unwrap()
    );
}

#[test]
fn unknown_osc_commands_fail_closed() {
    for body in ["\x1b]999;text\x07", "\x1b]1337;File=data\x07"] {
        assert!(decode(&paint(body)).is_err(), "{body:?}");
    }
}

#[test]
fn formatter_osc_commands_preserve_following_cells() {
    for command in [
        "0;title",
        "1;icon",
        "2;title",
        "4;0;rgb:ab/cd/ef",
        "7;file:///tmp",
        "8;;https://example.com",
        "10;rgb:ab/cd/ef",
        "11;rgb:ab/cd/ef",
    ] {
        for terminator in ["\x07", "\x1b\\"] {
            assert_eq!(
                decode(&paint(&format!("\x1b]{command}{terminator}› draft"))).unwrap(),
                decode(&paint("› draft")).unwrap()
            );
        }
    }
}
