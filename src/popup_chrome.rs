//! Shared popup layout. Text is sanitized by the caller before becoming a span.
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Color {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Quiet,
    White,
}

impl Color {
    fn index(self) -> u8 {
        match self {
            Self::Black => 0,
            Self::Red => 1,
            Self::Green => 2,
            Self::Yellow => 3,
            Self::Blue => 4,
            Self::Magenta => 5,
            Self::Cyan => 6,
            Self::Quiet => 8,
            Self::White => 15,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Style {
    pub(crate) fg: Option<Color>,
    pub(crate) bg: Option<Color>,
    pub(crate) bold: bool,
    pub(crate) dim: bool,
    pub(crate) reverse: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) text: String,
    pub(crate) style: Style,
}

pub(crate) type Row = Vec<Span>;

pub(crate) fn text(value: &str) -> Span {
    styled(value, Style::default())
}

pub(crate) fn styled(value: &str, style: Style) -> Span {
    Span {
        text: value.to_owned(),
        style,
    }
}

pub(crate) fn bold(value: &str, color: Color) -> Span {
    styled(
        value,
        Style {
            fg: Some(color),
            bold: true,
            ..Style::default()
        },
    )
}

pub(crate) fn dim(value: &str) -> Span {
    styled(
        value,
        Style {
            dim: true,
            ..Style::default()
        },
    )
}

fn border(value: &str, color: Color) -> Span {
    styled(
        value,
        Style {
            fg: Some(color),
            dim: true,
            ..Style::default()
        },
    )
}

pub(crate) fn render(rows: &[Row], color: bool) -> String {
    rows.iter()
        .map(|row| {
            let mut output = String::new();
            for span in row {
                let mut codes = Vec::new();
                if color {
                    if span.style.bold {
                        codes.push("1".to_owned());
                    }
                    if span.style.dim {
                        codes.push("2".to_owned());
                    }
                    if span.style.reverse {
                        codes.push("7".to_owned());
                    }
                    if let Some(fg) = span.style.fg {
                        let index = fg.index();
                        codes.push(
                            (if index < 8 {
                                30 + index
                            } else {
                                90 + index - 8
                            })
                            .to_string(),
                        );
                    }
                    if let Some(bg) = span.style.bg {
                        let index = bg.index();
                        codes.push(
                            (if index < 8 {
                                40 + index
                            } else {
                                100 + index - 8
                            })
                            .to_string(),
                        );
                    }
                }
                if !codes.is_empty() && !span.text.is_empty() {
                    output.push_str("\x1b[");
                    output.push_str(&codes.join(";"));
                    output.push('m');
                    output.push_str(&span.text);
                    output.push_str("\x1b[0m");
                } else {
                    output.push_str(&span.text);
                }
            }
            output
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn width(row: &Row) -> usize {
    row.iter()
        .flat_map(|span| span.text.chars())
        .map(|ch| ch.width().unwrap_or(0))
        .sum()
}

pub(crate) fn clip(row: &Row, columns: usize) -> Row {
    let mut result = Vec::new();
    let mut used = 0;
    for span in row {
        let mut value = String::new();
        for ch in span.text.chars() {
            let cells = ch.width().unwrap_or(0);
            if used + cells > columns {
                if !value.is_empty() {
                    result.push(styled(&value, span.style));
                }
                return result;
            }
            value.push(ch);
            used += cells;
        }
        if !value.is_empty() {
            result.push(styled(&value, span.style));
        }
    }
    result
}

pub(crate) fn pad(row: &Row, columns: usize) -> Row {
    let mut result = clip(row, columns);
    let remaining = columns.saturating_sub(width(&result));
    if remaining > 0 {
        result.push(text(&" ".repeat(remaining)));
    }
    result
}

/// Hard wrapping keeps diagnostic spaces and command bytes intact.
pub(crate) fn wrap(row: &Row, columns: usize) -> Vec<Row> {
    if columns == 0 {
        return vec![Vec::new()];
    }
    let mut rows = Vec::new();
    let mut current = Vec::new();
    let mut used = 0;
    for span in row {
        let mut part = String::new();
        for ch in span.text.chars() {
            let cells = ch.width().unwrap_or(0);
            if ch == '\n' || used + cells > columns {
                if !part.is_empty() {
                    current.push(styled(&part, span.style));
                    part.clear();
                }
                if !current.is_empty() || ch == '\n' {
                    rows.push(current);
                    current = Vec::new();
                }
                used = 0;
                if ch == '\n' {
                    continue;
                }
            }
            if cells > columns {
                part.push('…');
                used += 1;
            } else {
                part.push(ch);
                used += cells;
            }
        }
        if !part.is_empty() {
            current.push(styled(&part, span.style));
        }
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }
    rows
}

pub(crate) fn safe_text(text: &str) -> String {
    let mut safe = String::new();
    for character in text.chars() {
        if character.is_control()
            || matches!(character, '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
        {
            safe.extend(character.escape_default());
        } else {
            safe.push(character);
        }
    }
    safe
}

pub(crate) fn exact_wrap(text: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        let mut end = 0;
        let mut used = 0;
        let mut space = None;
        for (index, character) in remaining.char_indices() {
            let cells = character.width().unwrap_or(0);
            if used + cells > width {
                break;
            }
            used += cells;
            end = index + character.len_utf8();
            if character == ' ' {
                space = Some(end);
            }
        }
        if end == 0 {
            let character = remaining.chars().next().expect("nonempty remaining text");
            result.push("…".to_owned());
            remaining = &remaining[character.len_utf8()..];
            continue;
        }
        if end < remaining.len() {
            end = space.unwrap_or(end);
        }
        result.push(remaining[..end].to_owned());
        remaining = &remaining[end..];
    }
    if result.is_empty() {
        result.push(String::new());
    }
    result
}

fn align(left: Row, right: Row, columns: usize) -> Row {
    let left_width = width(&left);
    let right_width = width(&right);
    if right_width == 0 || left_width + right_width + usize::from(left_width > 0) > columns {
        return clip(&left, columns);
    }
    let mut row = left;
    row.push(text(&" ".repeat(columns - left_width - right_width)));
    row.extend(right);
    row
}

/// A pane or session id as a screen shows it. Rex ids are long UUIDs that
/// mean nothing to a person, so headers leave them out, and the Names list
/// clips any id to `PLACE_COLUMNS` cells, as 1.12.0 did.
pub(crate) const PLACE_COLUMNS: usize = 16;

pub(crate) fn place(id: &str) -> String {
    if id.starts_with("block:") || id.starts_with("session:") {
        String::new()
    } else {
        id.to_owned()
    }
}

pub(crate) fn clip_place(id: &str) -> String {
    let cells = |value: &str| width(&vec![text(value)]);
    if cells(id) <= PLACE_COLUMNS {
        return id.to_owned();
    }
    let mut out = String::new();
    for character in id.chars() {
        out.push(character);
        if cells(&out) > PLACE_COLUMNS - 1 {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

pub(crate) fn header(crumbs: &[&str], right: Row, columns: usize) -> Row {
    let mut row = vec![bold("◆ Namedrop", Color::Magenta)];
    for (index, crumb) in crumbs.iter().enumerate() {
        row.push(dim(" › "));
        row.push(if index + 1 == crumbs.len() {
            styled(
                crumb,
                Style {
                    bold: true,
                    ..Style::default()
                },
            )
        } else {
            dim(crumb)
        });
    }
    align(row, right, columns)
}

fn key_name(value: &str) -> String {
    match value {
        "Enter" => "↵".to_owned(),
        "Esc" => "esc".to_owned(),
        value => value.to_lowercase(),
    }
}

fn key_rank(key: &str) -> u8 {
    match key {
        "↑↓" | "←→" | "↑/↓" | "←/→" => 0,
        "↵" | "Enter" => 1,
        "esc" | "Esc" => 3,
        _ => 2,
    }
}

fn hints(pairs: &[(&str, &str)], labels: bool) -> Row {
    let mut row = Vec::new();
    for (index, (key, label)) in pairs.iter().enumerate() {
        if index > 0 {
            row.push(text("  "));
        }
        row.push(bold(&key_name(key), Color::Magenta));
        if labels || key_rank(key) == 3 {
            row.push(dim(&format!(" {}", label.to_lowercase())));
        }
    }
    row
}

pub(crate) fn footer(pairs: &[(&str, &str)], right: &str, columns: usize) -> Row {
    let mut pairs = pairs.to_vec();
    pairs.sort_by_key(|(key, _)| key_rank(key));
    let mut left = hints(&pairs, true);
    if width(&left) > columns {
        left = hints(&pairs, false);
    }
    while width(&left) > columns && pairs.len() > 1 {
        pairs.remove(0);
        left = hints(&pairs, false);
    }
    if width(&left) > columns {
        left = pairs
            .last()
            .map(|(key, _)| vec![bold(&key_name(key), Color::Magenta)])
            .unwrap_or_default();
    }
    align(left, vec![dim(right)], columns)
}

pub(crate) fn footer_rows(pairs: &[(&str, &str)], right: &str, columns: usize) -> Vec<Row> {
    let mut pairs = pairs.to_vec();
    pairs.sort_by_key(|(key, _)| key_rank(key));
    let available = if right.is_empty() {
        columns
    } else {
        columns.saturating_sub(width(&vec![dim(right)]) + 1)
    };
    let left = hints(&pairs, true);
    if width(&left) <= available {
        return vec![align(left, vec![dim(right)], columns)];
    }
    for split in (1..pairs.len()).rev() {
        let first = hints(&pairs[..split], true);
        let last = hints(&pairs[split..], true);
        if width(&first) <= columns && width(&last) <= available {
            return vec![first, align(last, vec![dim(right)], columns)];
        }
    }
    vec![align(
        footer(&pairs, "", available),
        vec![dim(right)],
        columns,
    )]
}

pub(crate) fn inner_width(columns: usize) -> usize {
    if columns < 40 { columns } else { columns - 4 }
}

pub(crate) fn card(
    title: &str,
    body: Vec<Row>,
    color: Color,
    meta: &str,
    columns: usize,
    selected: Option<usize>,
) -> Vec<Row> {
    if columns < 40 {
        let mut rows = vec![align(vec![bold(title, color)], vec![dim(meta)], columns)];
        for (index, row) in body.iter().enumerate() {
            for mut line in wrap(row, columns) {
                if selected == Some(index) {
                    line = selection(&line, columns);
                }
                rows.push(line);
            }
        }
        return rows;
    }
    let inner = columns - 2;
    let ending = if meta.is_empty() { "╮" } else { "─╮" };
    let meta = if meta.is_empty() {
        Vec::new()
    } else {
        clip(&vec![dim(&format!(" {meta} "))], inner / 2)
    };
    let title = clip(
        &vec![bold(&format!(" {title} "), color)],
        columns.saturating_sub(2 + width(&meta) + width(&vec![text(ending)])),
    );
    let mut top = vec![border("╭─", color)];
    top.extend(title);
    top.push(border(
        &"─".repeat(
            columns.saturating_sub(width(&top) + width(&meta) + width(&vec![text(ending)])),
        ),
        color,
    ));
    top.extend(meta);
    top.push(border(ending, color));
    let mut rows = vec![top];
    for (index, row) in body.iter().enumerate() {
        for line in wrap(row, inner_width(columns)) {
            let mut content = vec![text(" ")];
            content.extend(line);
            content = pad(&content, inner);
            if selected == Some(index) {
                content = selection(&content, inner);
            }
            let mut row = vec![border("│", color)];
            row.extend(content);
            row.push(border("│", color));
            rows.push(row);
        }
    }
    rows.push(vec![border(&format!("╰{}╯", "─".repeat(inner)), color)]);
    rows
}

/// Whether colour may be used: `NO_COLOR` set to a non-empty value turns it
/// off, as the convention (no-color.org) and 1.12.0 do.
pub(crate) fn color_allowed() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

pub(crate) fn selection(row: &Row, columns: usize) -> Row {
    let mut row = pad(row, columns);
    // A status pill keeps its own colour inside the band.
    for span in &mut row {
        span.style.bg.get_or_insert(Color::Quiet);
    }
    row
}

pub(crate) fn pill(status: &str) -> Row {
    let (symbol, label, background, foreground) = match status {
        "idle" | "Idle" => ("●", "idle", Color::Green, Color::Black),
        "working" | "Working" | "busy" | "running" => ("●", "working", Color::Green, Color::Black),
        "blocked" | "Blocked" | "attention" => ("▲", "blocked", Color::Yellow, Color::Black),
        "needs you" | "Needs you" => ("▲", "needs you", Color::Yellow, Color::Black),
        "off" | "delivery off" | "Delivery off" => ("✕", "delivery off", Color::Red, Color::Black),
        "failed" | "Failed" => ("✕", "failed", Color::Red, Color::Black),
        "held" | "Held" => ("▲", "held", Color::Yellow, Color::Black),
        "cancelled" | "Cancelled" => ("▲", "cancelled", Color::Yellow, Color::Black),
        "sent" | "Sent" => ("●", "sent", Color::Blue, Color::Black),
        "received" | "Received" => ("●", "received", Color::Blue, Color::Black),
        "settled" | "Settled" => ("●", "settled", Color::Blue, Color::Black),
        "unknown" | "Unknown" | "" => ("○", "unknown", Color::Quiet, Color::White),
        other => ("○", other, Color::Quiet, Color::White),
    };
    vec![styled(
        &format!(" {symbol} {label} "),
        Style {
            fg: Some(foreground),
            bg: Some(background),
            bold: false,
            ..Style::default()
        },
    )]
}

pub(crate) fn tiles(items: &[(&str, &str, Color)], columns: usize) -> Vec<Row> {
    if items.is_empty() {
        return Vec::new();
    }
    if columns < 40 {
        return items
            .iter()
            .flat_map(|(number, label, color)| {
                wrap(
                    &vec![bold(number, *color), dim(&format!(" {label}"))],
                    columns,
                )
            })
            .collect();
    }
    let gaps = 2 * (items.len() - 1);
    let tile_width = columns.saturating_sub(gaps) / items.len();
    if tile_width < 3 {
        return Vec::new();
    }
    let mut rows = vec![Vec::new(); 4];
    for (index, (number, label, color)) in items.iter().enumerate() {
        if index > 0 {
            for row in &mut rows {
                row.push(text("  "));
            }
        }
        rows[0].push(border(&format!("╭{}╮", "─".repeat(tile_width - 2)), *color));
        rows[1].push(border("│", *color));
        rows[1].extend(pad(
            &vec![bold(&format!(" {number}"), *color)],
            tile_width - 2,
        ));
        rows[1].push(border("│", *color));
        rows[2].push(border("│", *color));
        rows[2].extend(pad(&vec![dim(&format!(" {label}"))], tile_width - 2));
        rows[2].push(border("│", *color));
        rows[3].push(border(&format!("╰{}╯", "─".repeat(tile_width - 2)), *color));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selected_row_keeps_its_status_pill_colour() {
        let mut row = vec![text("@claude  ")];
        row.extend(pill("idle"));
        let band = selection(&row, 40);
        let idle = band.iter().find(|span| span.text.contains("idle")).unwrap();
        assert_eq!(idle.style.bg, Some(Color::Green));
        assert_eq!(band[0].style.bg, Some(Color::Quiet));
    }

    #[test]
    fn rex_ids_stay_out_of_headers_and_clip_in_lists() {
        assert_eq!(place("block:01a23e46-a1c0-758d-9c1d-89cef6dcf0c0"), "");
        assert_eq!(place("session:01a23e46"), "");
        assert_eq!(place("w1:p2"), "w1:p2");
        assert_eq!(clip_place("w1:p2"), "w1:p2");
        let clipped = clip_place("block:01a23e46-a1c0-758d-9c1d-89cef6dcf0c0");
        assert_eq!(clipped, "block:01a23e46-…");
        assert_eq!(width(&vec![text(&clipped)]), PLACE_COLUMNS);
    }

    fn strip_sgr(text: &str) -> String {
        let mut output = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                assert_eq!(chars.next(), Some('['));
                let mut code = String::new();
                for ch in chars.by_ref() {
                    if ch == 'm' {
                        break;
                    }
                    code.push(ch);
                }
                for code in code.split(';').map(|code| code.parse::<u8>().unwrap()) {
                    assert!(
                        matches!(code, 0 | 1 | 2 | 7 | 30..=37 | 40..=47 | 90..=97 | 100..=107)
                    );
                }
            } else {
                output.push(ch);
            }
        }
        output
    }

    #[test]
    fn every_primitive_has_one_plain_and_painted_layout() {
        for columns in [0, 1, 2, 9, 24, 39, 40, 74, 76] {
            let mut rows = vec![header(&["Names", "@統括"], vec![dim("w1:p1")], columns)];
            let mut body = vec![bold("❯ @cafe\u{301}", Color::Cyan), text("  ")];
            body.extend(pill("working"));
            rows.extend(card(
                "names",
                vec![body],
                Color::Cyan,
                "3 named",
                columns,
                Some(0),
            ));
            rows.extend(tiles(
                &[
                    ("2", "agents", Color::Green),
                    ("0", "waiting", Color::White),
                ],
                columns,
            ));
            rows.push(footer(
                &[("esc", "close"), ("r", "refresh"), ("↑↓", "select")],
                "facts 25s",
                columns,
            ));
            let plain = render(&rows, false);
            assert_eq!(strip_sgr(&render(&rows, true)), plain);
            for row in rows {
                assert!(width(&row) <= columns, "{columns}: {row:?}");
            }
        }
    }

    #[test]
    fn selection_background_covers_every_inner_span_and_padding() {
        let rows = card(
            "names",
            vec![vec![
                bold("❯", Color::Magenta),
                text(" "),
                bold("@claude", Color::Cyan),
            ]],
            Color::Cyan,
            "",
            74,
            Some(0),
        );
        let row = &rows[1];
        assert_eq!(width(row), 74);
        assert_eq!(row.first().unwrap().style.bg, None);
        assert_eq!(row.last().unwrap().style.bg, None);
        assert!(
            row[1..row.len() - 1]
                .iter()
                .all(|span| span.style.bg == Some(Color::Quiet))
        );
        assert!(render(std::slice::from_ref(row), true).contains(";100m"));
    }

    #[test]
    fn diagnostic_wrapping_preserves_spaces_and_bytes() {
        let original = "spaces  stay; $ ~/a-very-long-path/command --argument='keep  this'";
        let rows = wrap(&vec![text(original)], 11);
        assert_eq!(
            rows.iter()
                .map(|row| render(std::slice::from_ref(row), false))
                .collect::<String>(),
            original
        );
        assert!(rows.iter().all(|row| width(row) <= 11));
        let rows = wrap(&vec![text("日本語 cafe\u{301}")], 1);
        assert!(rows.iter().all(|row| width(row) <= 1));
    }

    #[test]
    fn live_status_words_keep_their_existing_meaning() {
        for status in ["busy", "running", "working", "idle"] {
            let row = pill(status);
            assert_eq!(row[0].style.bg, Some(Color::Green), "{status}");
        }
        for status in ["attention", "blocked", "Needs you"] {
            let row = pill(status);
            assert_eq!(row[0].style.bg, Some(Color::Yellow), "{status}");
        }
        assert_eq!(render(&[pill("busy")], false), " ● working ");
        assert_eq!(render(&[pill("attention")], false), " ▲ blocked ");
    }

    #[test]
    fn diagnostic_safety_preserves_script_and_emoji_joiners() {
        let value = "👩\u{200d}💻 and script\u{200c}text";
        assert_eq!(safe_text(value), value);
        for character in ['\u{061c}', '\u{00ad}', '\u{206f}', '\u{e0001}'] {
            assert!(!safe_text(&character.to_string()).contains(character));
        }
    }

    #[test]
    fn unknown_status_cannot_choose_a_colour() {
        let row = pill("working {c1|hijack}");
        assert_eq!(row[0].style.bg, Some(Color::Quiet));
        assert_eq!(row[0].style.fg, Some(Color::White));
        assert!(render(&[row], false).contains("{c1|hijack}"));
    }

    #[test]
    fn footer_orders_navigation_enter_actions_then_escape() {
        let row = footer(
            &[
                ("esc", "close"),
                ("r", "refresh"),
                ("↵", "save"),
                ("↑↓", "type"),
            ],
            "",
            74,
        );
        assert_eq!(
            render(&[row], false),
            "↑↓ type  ↵ save  r refresh  esc close"
        );
    }

    #[test]
    fn persona_footer_keeps_every_label_at_rex_widths() {
        let pairs = [
            ("↵", "save"),
            ("e", "edit"),
            ("g", "generic"),
            ("a", "use suggestion"),
            ("s", "suggest again"),
            ("esc", "cancel"),
        ];
        for columns in [50, 60, 72] {
            let rows = footer_rows(&pairs, "", columns);
            let plain = render(&rows, false);
            for (key, label) in pairs {
                assert!(
                    plain.contains(&format!("{key} {label}")),
                    "{columns}: {plain}"
                );
            }
            assert!(rows.len() <= 2);
            assert!(rows.iter().all(|row| width(row) <= columns));
        }
    }

    #[test]
    fn keys_only_footer_still_reserves_the_page_indicator() {
        let pairs = [
            ("↑↓", "select"),
            ("←→", "page"),
            ("↵", "manage"),
            ("n", "name this pane"),
            ("r", "refresh"),
            ("esc", "close"),
        ];
        for columns in 15..=100 {
            let rows = footer_rows(&pairs, "1 / 2", columns);
            assert!(rows.iter().all(|row| width(row) <= columns));
            assert!(render(&rows, false).ends_with("1 / 2"));
        }
    }

    #[test]
    fn footer_reserves_metadata_on_only_the_last_wrapped_line() {
        let pairs = [("↑↓", "scroll 1/2"), ("r", "refresh"), ("esc", "close")];
        let rows = footer_rows(&pairs, "facts 25s · summary 21s", 40);
        let plain = render(&rows, false);
        assert_eq!(rows.len(), 2);
        for pair in [
            "↑↓ scroll 1/2",
            "r refresh",
            "esc close",
            "facts 25s · summary 21s",
        ] {
            assert!(plain.contains(pair), "{plain}");
        }
    }

    #[test]
    fn variation_selectors_use_the_same_cells_for_measurement_and_wrapping() {
        let row = vec![text("⚠️ ⚠️")];
        assert_eq!(width(&row), 3);
        let rows = card("note", vec![row], Color::Yellow, "", 40, None);
        assert!(rows.iter().all(|row| width(row) == 40));
    }

    #[test]
    fn pills_preserve_needs_you_and_use_plain_black_text() {
        let row = pill("Needs you");
        assert_eq!(render(std::slice::from_ref(&row), false), " ▲ needs you ");
        assert_eq!(row[0].style.fg, Some(Color::Black));
        assert!(!row[0].style.bold);
    }

    #[test]
    fn narrow_footers_keep_escape_last_and_keep_its_label_when_it_fits() {
        let pairs = [
            ("↑↓", "select"),
            ("↵", "save"),
            ("a", "use suggestion"),
            ("s", "suggest again"),
            ("esc", "cancel"),
        ];
        for columns in 3..=76 {
            let row = footer(&pairs, "", columns);
            assert!(width(&row) <= columns);
            let plain = render(&[row], false);
            if columns >= 10 {
                assert!(
                    plain.trim_end().ends_with("esc cancel"),
                    "{columns}: {plain}"
                );
            } else {
                assert!(plain.trim_end().ends_with("esc"), "{columns}: {plain}");
            }
        }
    }

    #[test]
    fn narrow_cards_keep_headings_without_borders() {
        let rows = card(
            "identity",
            vec![vec![text("body")]],
            Color::Cyan,
            "",
            24,
            None,
        );
        assert_eq!(render(&rows, false), "identity\nbody");
        assert!(rows[0][0].style.bold);
    }
}
