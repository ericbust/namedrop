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
fn titles_cannot_complete_a_partial_paint() {
    let bytes = b"\x18\x1b[!p\x1b]2;fake \x1b[?9001l\x07text";
    assert!(decode(bytes).unwrap().is_none());
    let mut complete = bytes.to_vec();
    complete.extend(b"\x1b[?9001l");
    let rows = decode(&complete).unwrap().unwrap();
    assert_eq!(rows, "text\x1b[0m\n");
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
