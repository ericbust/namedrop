//! Pure views for naming and the guided tour.
use crate::{
    agent_status_ui::{sanitize, wrap},
    popup_chrome::{self as chrome, Color, Row, Span, Style},
};
use namedrop::{
    PaneAddressRecord, PaneType,
    tour::{PageAction, Presentation},
};

fn prose(value: &str, width: usize) -> Vec<Row> {
    value
        .split('\n')
        .flat_map(|line| wrap(&sanitize(line), chrome::inner_width(width)))
        .map(|line| vec![chrome::text(&line)])
        .collect()
}

fn start(parts: &[&str], context: &str, width: usize) -> Vec<Row> {
    vec![
        chrome::header(parts, vec![chrome::dim(&sanitize(context))], width),
        vec![],
    ]
}

fn finish(mut rows: Vec<Row>, pairs: &[(&str, &str)], right: &str, width: usize) -> Vec<Row> {
    rows.push(vec![]);
    rows.push(chrome::footer(pairs, right, width));
    rows
}

fn identity(address: &PaneAddressRecord) -> String {
    if address.pane_type == PaneType::Terminal {
        "Runs shell commands.".into()
    } else {
        address
            .persona
            .as_deref()
            .map(sanitize)
            .unwrap_or_else(|| "Generic. No specialization; still takes ordinary work.".into())
    }
}

fn status(address: &PaneAddressRecord) -> &str {
    if address.collaboration_disabled {
        "delivery off"
    } else {
        address.agent_status.as_deref().unwrap_or("unknown")
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ManageView<'a> {
    pub(crate) addresses: &'a [PaneAddressRecord],
    pub(crate) selected: usize,
    pub(crate) notice: &'a str,
    pub(crate) error: Option<&'a str>,
    pub(crate) context: &'a str,
    pub(crate) page_size: usize,
}

pub(crate) fn manage(view: &ManageView<'_>, width: usize) -> Vec<Row> {
    manage_rows(view, width, true)
}

pub(crate) fn manage_page(view: &ManageView<'_>, width: usize, height: usize) -> (Vec<Row>, usize) {
    for persona in [true, false] {
        for page_size in (1..=view.page_size).rev() {
            let candidate = ManageView { page_size, ..*view };
            let rows = if persona {
                manage(&candidate, width)
            } else {
                manage_rows(&candidate, width, false)
            };
            if rows.len() <= height || (!persona && page_size == 1) {
                return (rows, page_size);
            }
        }
    }
    unreachable!("a manager page always has at least one row")
}

fn manage_rows(view: &ManageView<'_>, width: usize, show_persona: bool) -> Vec<Row> {
    let ManageView {
        addresses,
        selected,
        notice,
        error,
        context,
        page_size,
    } = *view;
    let mut rows = start(
        &["Names"],
        &format!("{} named · {}", addresses.len(), sanitize(context)),
        width,
    );
    let mut body = Vec::new();
    let page = selected / page_size;
    let name_columns = addresses
        .iter()
        .map(|address| {
            chrome::width(&vec![chrome::text(&format!(
                "@{}",
                sanitize(&address.alias)
            ))])
        })
        .max()
        .unwrap_or(10)
        .clamp(10, 20);
    for (i, address) in addresses
        .iter()
        .enumerate()
        .skip(page * page_size)
        .take(page_size)
    {
        let mut row = vec![chrome::bold(
            if i == selected { "❯ " } else { "  " },
            Color::Magenta,
        )];
        let name = vec![chrome::bold(
            &format!("@{}", sanitize(&address.alias)),
            Color::Cyan,
        )];
        let columns = if width < 40 {
            chrome::inner_width(width).saturating_sub(2)
        } else {
            name_columns
        };
        let name = if chrome::width(&name) > columns {
            let mut clipped = chrome::clip(&name, columns.saturating_sub(1));
            clipped.push(chrome::bold("…", Color::Cyan));
            clipped
        } else {
            name
        };
        row.extend(chrome::pad(&name, columns));
        if width < 40 {
            body.push(row);
            continue;
        }
        row.push(chrome::dim(&format!("  {:9} ", address.pane_type.as_str())));
        row.extend(chrome::pill(&sanitize(status(address))));
        // Herdr labels a named pane with its own mention, which the name
        // column already shows, so the pane id says more there.
        let mention = format!("@{}", address.alias);
        let location = address
            .pane_label
            .as_deref()
            .filter(|label| *label != mention && *label != address.alias)
            .or(address.pane_id.as_deref())
            .or(address.pane_label.as_deref())
            .unwrap_or("No pane");
        let location = sanitize(location);
        let location_width = chrome::width(&vec![chrome::text(&location)]);
        let gap = chrome::inner_width(width)
            .saturating_sub(chrome::width(&row) + location_width)
            .max(2);
        row.push(chrome::dim(&format!("{}{location}", " ".repeat(gap))));
        body.push(row);
    }
    if addresses.is_empty() {
        body.extend(prose(
            "No named panes yet. Press N to name this pane.",
            width,
        ));
    }
    rows.extend(chrome::card(
        "names",
        body,
        Color::Cyan,
        "",
        width,
        (!addresses.is_empty()).then_some(selected % page_size),
    ));
    if show_persona && let Some(address) = addresses.get(selected) {
        let mut body = prose(&identity(address), width);
        if let Some(first) = body.first_mut() {
            first.insert(
                0,
                chrome::bold(&format!("@{}  ", sanitize(&address.alias)), Color::Cyan),
            );
        }
        rows.extend(chrome::card(
            "persona",
            body,
            Color::Yellow,
            "",
            width,
            None,
        ));
    }
    if !notice.is_empty() {
        rows.extend(chrome::card(
            "note",
            prose(notice, width),
            Color::Blue,
            "",
            width,
            None,
        ));
    }
    if let Some(error) = error {
        rows.extend(chrome::card(
            "needs attention",
            prose(error, width),
            Color::Yellow,
            "",
            width,
            None,
        ));
    }
    let offer_tour = addresses.is_empty() && error.is_none();
    if offer_tour {
        rows.push(vec![chrome::dim("Press T for the tour.")]);
    }
    let mut pairs = Vec::new();
    if !addresses.is_empty() {
        pairs.push(("↑↓", "select"));
    }
    if addresses.len() > page_size {
        pairs.push(("←→", "page"));
    }
    if !addresses.is_empty() {
        pairs.push(("↵", "manage"));
    }
    pairs.extend([("n", "name this pane"), ("r", "refresh")]);
    if offer_tour {
        pairs.push(("t", "tour"));
    }
    pairs.push(("esc", "close"));
    finish(rows, &pairs, "", width)
}

pub(crate) fn action(address: &PaneAddressRecord, width: usize) -> Vec<Row> {
    let alias = format!("@{}", sanitize(&address.alias));
    let mut rows = start(
        &["Names", &alias],
        address.pane_id.as_deref().unwrap_or(""),
        width,
    );
    let mut state = chrome::pill(&sanitize(status(address)));
    state.push(chrome::dim(&format!(
        "  {} · delivery {}",
        address.pane_type.as_str(),
        if address.collaboration_disabled {
            "off"
        } else {
            "on"
        }
    )));
    let mut body = vec![state, vec![]];
    body.extend(prose(&format!("Persona  {}", identity(address)), width));
    rows.extend(chrome::card(&alias, body, Color::Cyan, "", width, None));
    let toggle = if address.collaboration_disabled {
        ("e", "Enable delivery")
    } else {
        ("d", "Disable delivery")
    };
    let action = |key: &str, label: &str| {
        vec![
            chrome::bold(key, Color::Magenta),
            chrome::text(" "),
            if key == "x" {
                chrome::bold(label, Color::Red)
            } else {
                chrome::text(label)
            },
        ]
    };
    let groups = [
        (
            ("r", "Rename"),
            if address.pane_type == PaneType::Agent {
                Some(("p", "Edit persona"))
            } else {
                None
            },
        ),
        (("b", "Attach to this pane"), Some(toggle)),
        (("u", "Detach from pane"), Some(("x", "Remove name"))),
    ];
    let mut body = Vec::new();
    for (left, right) in groups {
        let left = action(left.0, left.1);
        if width < 55 {
            body.push(left);
            if let Some(right) = right {
                body.push(action(right.0, right.1));
            }
        } else {
            let mut row = chrome::pad(&left, chrome::inner_width(width) / 2);
            if let Some(right) = right {
                row.extend(action(right.0, right.1));
            }
            body.push(row);
        }
    }
    rows.extend(chrome::card(
        "actions",
        body,
        Color::Magenta,
        "",
        width,
        None,
    ));
    finish(rows, &[("esc", "back")], "", width)
}

/// `kind` is `None` until a type is detected or chosen; nothing is marked then.
pub(crate) fn name(
    alias: &str,
    kind: Option<PaneType>,
    context: &str,
    notice: &str,
    width: usize,
) -> Vec<Row> {
    let mut rows = start(&["Name this pane"], context, width);
    let input = vec![
        chrome::bold(&format!("@{}", sanitize(alias)), Color::Cyan),
        chrome::styled(
            "▌",
            Style {
                fg: Some(Color::Magenta),
                ..Style::default()
            },
        ),
    ];
    rows.extend(chrome::card(
        "mention name",
        vec![
            input,
            vec![chrome::dim("Letters, digits and single hyphens.")],
        ],
        Color::Cyan,
        "",
        width,
        None,
    ));
    let options = [
        (PaneType::Agent, "agent", "receives tasks"),
        (PaneType::Terminal, "terminal", "runs shell commands"),
    ];
    let body = options
        .iter()
        .map(|(value, label, description)| {
            let selected = kind == Some(*value);
            vec![
                chrome::bold(if selected { "❯ " } else { "  " }, Color::Magenta),
                chrome::text(&format!(
                    "{} {:9} ",
                    if selected { "●" } else { "○" },
                    label
                )),
                chrome::dim(description),
            ]
        })
        .collect();
    rows.extend(chrome::card(
        "pane type",
        body,
        Color::Magenta,
        "",
        width,
        kind.map(|kind| if kind == PaneType::Agent { 0 } else { 1 }),
    ));
    if !notice.is_empty() {
        rows.extend(chrome::card(
            "needs attention",
            prose(notice, width),
            Color::Yellow,
            "",
            width,
            None,
        ));
    }
    finish(
        rows,
        &[("↑↓", "type"), ("↵", "save"), ("esc", "cancel")],
        "",
        width,
    )
}

pub(crate) struct PersonaView<'a> {
    pub(crate) alias: &'a str,
    pub(crate) draft: &'a str,
    pub(crate) editing: bool,
    pub(crate) suggestion: Option<&'a Result<String, String>>,
    pub(crate) working: bool,
    pub(crate) elapsed: u64,
    pub(crate) notice: &'a str,
}

pub(crate) fn persona(view: &PersonaView<'_>, width: usize) -> Vec<Row> {
    let alias = format!("@{}", sanitize(view.alias));
    let mut rows = start(&["Names", &alias, "Persona"], "", width);
    let mut body = if view.draft.is_empty() && !view.editing {
        vec![vec![chrome::dim(
            "Generic. No specialization; still takes ordinary work.",
        )]]
    } else {
        prose(view.draft, width)
    };
    if body.len() > 4 {
        body.truncate(4);
        body[3] = chrome::clip(&body[3], chrome::inner_width(width).saturating_sub(1));
        body[3].push(chrome::text("…"));
    }
    if view.editing
        && let Some(last) = body.last_mut()
    {
        *last = chrome::clip(last, chrome::inner_width(width).saturating_sub(1));
        last.push(chrome::bold("▌", Color::Magenta));
    }
    rows.extend(chrome::card(
        "persona",
        body,
        Color::Yellow,
        "",
        width,
        None,
    ));
    let title = if view.working {
        "suggestion"
    } else if matches!(view.suggestion, Some(Err(_))) {
        "no suggestion"
    } else {
        "suggestion"
    };
    let mut body = if view.working {
        vec![vec![chrome::dim(&format!("Suggesting… {}s", view.elapsed))]]
    } else {
        match view.suggestion {
            Some(Ok(text)) | Some(Err(text)) => prose(text, width),
            None => vec![vec![chrome::dim("No suggestion asked for")]],
        }
    };
    if body.len() > 4 {
        body.truncate(4);
        body[3] = chrome::clip(&body[3], chrome::inner_width(width).saturating_sub(1));
        body[3].push(chrome::text("…"));
    }
    rows.extend(chrome::card(title, body, Color::Blue, "", width, None));
    if !view.notice.is_empty() {
        rows.extend(chrome::card(
            "note",
            prose(view.notice, width),
            Color::Yellow,
            "",
            width,
            None,
        ));
    }
    let pairs = if view.editing {
        vec![("↵", "done"), ("esc", "cancel")]
    } else {
        vec![
            ("↵", "save"),
            ("e", "edit"),
            ("g", "generic"),
            ("a", "use suggestion"),
            ("s", "suggest again"),
            ("esc", "cancel"),
        ]
    };
    finish(rows, &pairs, "", width)
}

fn tour_line(line: &str) -> Row {
    if line.starts_with("  ") {
        return vec![chrome::styled(
            line,
            Style {
                fg: Some(Color::Cyan),
                ..Default::default()
            },
        )];
    }
    let mut row = Vec::new();
    let mut rest = line;
    while let Some(index) = rest.find('@') {
        row.push(chrome::text(&rest[..index]));
        rest = &rest[index..];
        let end = rest
            .char_indices()
            .skip(1)
            .find(|(_, ch)| !ch.is_ascii_alphanumeric() && *ch != '-')
            .map_or(rest.len(), |(index, _)| index);
        row.push(chrome::bold(&rest[..end], Color::Cyan));
        rest = &rest[end..];
    }
    row.push(chrome::text(rest));
    row
}

pub(crate) fn tour(
    presentation: &Presentation,
    index: usize,
    notice: Option<&str>,
    width: usize,
) -> Vec<Row> {
    let mut dots = Vec::new();
    for i in 0..presentation.pages.len() {
        if i > 0 {
            dots.push(chrome::text(" "));
        }
        dots.push(if i == index {
            chrome::bold("●", Color::Magenta)
        } else {
            chrome::dim("○")
        });
    }
    let mut rows = vec![chrome::header(&["Tour"], dots, width), vec![]];
    let page = &presentation.pages[index];
    if let Some(notice) = notice {
        rows.extend(chrome::card(
            "note",
            prose(notice, width),
            Color::Yellow,
            "",
            width,
            None,
        ));
    }
    let body = namedrop::tour::wrapped_body(page, chrome::inner_width(width))
        .into_iter()
        .map(|line| tour_line(&line))
        .collect();
    rows.extend(chrome::card(
        &page.title,
        body,
        Color::Magenta,
        "",
        width,
        None,
    ));
    let mut pairs = vec![("←→", "page")];
    if page.action == Some(PageAction::Name) {
        pairs.push(("n", "name this pane"));
    }
    pairs.push(("esc", "close"));
    finish(
        rows,
        &pairs,
        &format!("{} / {}", index + 1, presentation.pages.len()),
        width,
    )
}

pub(crate) fn message(
    crumbs: &[&str],
    title: &str,
    message: &str,
    color: Color,
    pairs: &[(&str, &str)],
    width: usize,
) -> Vec<Row> {
    let mut rows = start(crumbs, "", width);
    rows.extend(chrome::card(
        title,
        prose(message, width),
        color,
        "",
        width,
        None,
    ));
    finish(rows, pairs, "", width)
}

pub(crate) fn advice_pages(
    advice: &serde_json::Value,
    width: usize,
    height: usize,
) -> Vec<Vec<Row>> {
    let limit = chrome::inner_width(width).max(1);
    let mut body: Vec<Row> = Vec::new();
    // Each paragraph is wrapped losslessly, since its commands are copied from
    // here, and set apart from the next by a blank row.
    let paragraph = |body: &mut Vec<Row>, text: &str, look: fn(&str) -> Span| {
        if !body.is_empty() {
            body.push(Vec::new());
        }
        for line in text.lines() {
            body.extend(
                chrome::exact_wrap(&chrome::safe_text(line), limit)
                    .into_iter()
                    .map(|line| vec![look(&line)]),
            );
        }
    };
    for (key, look) in [
        (
            "summary",
            (|line: &str| {
                chrome::styled(
                    line,
                    Style {
                        bold: true,
                        ..Default::default()
                    },
                )
            }) as fn(&str) -> Span,
        ),
        ("explanation", chrome::text as fn(&str) -> Span),
        ("fix", chrome::text as fn(&str) -> Span),
    ] {
        if let Some(value) = advice[key].as_str() {
            paragraph(&mut body, value, look);
        }
    }
    let steps: Vec<&str> = advice["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .collect();
    if !steps.is_empty() {
        body.push(Vec::new());
    }
    for step in steps {
        let command = step.trim_start().starts_with("codex ");
        for (index, line) in
            chrome::exact_wrap(&chrome::safe_text(step), limit.saturating_sub(2).max(1))
                .into_iter()
                .enumerate()
        {
            body.push(if command {
                vec![
                    chrome::dim(if index == 0 { "$ " } else { "  " }),
                    chrome::styled(
                        &line,
                        Style {
                            fg: Some(Color::Cyan),
                            ..Default::default()
                        },
                    ),
                ]
            } else {
                vec![chrome::text(&line)]
            });
        }
    }
    let capacity = height.saturating_sub(if width < 40 { 5 } else { 6 }).max(1);
    let count = body.len().div_ceil(capacity).max(1);
    (0..count)
        .map(|index| {
            let mut rows = start(&["Name this pane", "App server"], "", width);
            let body = body
                .iter()
                .skip(index * capacity)
                .take(capacity)
                .cloned()
                .collect();
            rows.extend(chrome::card(
                "needs attention",
                body,
                Color::Yellow,
                "",
                width,
                None,
            ));
            let mut pairs = Vec::new();
            if count > 1 {
                pairs.push(("←→", "page"));
            }
            pairs.push(("esc", "close"));
            finish(rows, &pairs, &format!("{} / {count}", index + 1), width)
        })
        .collect()
}

/// A typed answer. A label ending in `@` asks for a name, which reads like the
/// naming screen; anything else is a yes/no question about a change.
pub(crate) fn input(label: &str, draft: &str, width: usize) -> Vec<Row> {
    let cursor = chrome::bold("▌", Color::Magenta);
    if label.ends_with('@') {
        let mut rows = start(&["Names", "Rename"], "", width);
        let mut body = vec![vec![
            chrome::bold(&format!("@{}", sanitize(draft)), Color::Cyan),
            cursor,
        ]];
        body.push(vec![chrome::dim("Letters, digits and single hyphens.")]);
        rows.extend(chrome::card("new name", body, Color::Cyan, "", width, None));
        return finish(rows, &[("↵", "save"), ("esc", "cancel")], "", width);
    }
    let question = label.trim_end().trim_end_matches("[y/N]:").trim_end();
    let mut rows = start(&["Names", "Confirm"], "", width);
    let mut body = prose(question, width);
    body.push(Vec::new());
    body.push(vec![
        chrome::dim("Type y to confirm: "),
        chrome::text(&sanitize(draft)),
        cursor,
    ]);
    rows.extend(chrome::card(
        "confirm",
        body,
        Color::Yellow,
        "",
        width,
        None,
    ));
    finish(rows, &[("↵", "answer"), ("esc", "cancel")], "", width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn address(alias: &str, pane_type: PaneType) -> PaneAddressRecord {
        serde_json::from_value(json!({
            "id": "address-1", "role_id": "role-1", "role_name": "agent", "role_description": "",
            "alias": alias, "pane_type": pane_type, "lifecycle": "occupied", "pane_id": "w1:p2",
            "pane_label": "w1:p2", "agent_session_id": "session-1", "occupant_label": "Claude",
            "agent_status": "idle", "retired": false, "collaboration_disabled": false
        }))
        .unwrap()
    }

    fn fixtures(width: usize) -> Vec<(&'static str, Vec<Row>)> {
        let mut addresses = vec![
            address("shell", PaneType::Terminal),
            address("claude", PaneType::Agent),
            address("codex", PaneType::Agent),
        ];
        for (index, address) in addresses.iter_mut().enumerate() {
            let pane = format!("w1:p{}", index + 1);
            address.pane_id = Some(pane.clone());
            address.pane_label = Some(pane);
        }
        addresses[0].agent_status = None;
        let suggestion = Ok("Reviews changes and checks behavior before release.".into());
        vec![
            ("input", input("New name: @", "reviewer", width)),
            (
                "confirm",
                input(
                    "Remove this name and its reserved aliases?\nHistory is kept; its pane and agent stay open. [y/N]: ",
                    "y",
                    width,
                ),
            ),
            (
                "app-server",
                advice_pages(
                    &serde_json::from_str(include_str!("../tests/fixtures/tui-app-server.json"))
                        .unwrap(),
                    width,
                    24,
                )
                .remove(0),
            ),
            (
                "manage",
                manage(
                    &ManageView {
                        addresses: &addresses,
                        selected: 0,
                        notice: "",
                        error: None,
                        context: "w1",
                        page_size: 8,
                    },
                    width,
                ),
            ),
            ("action", action(&addresses[1], width)),
            (
                "name",
                name("reviewer", Some(PaneType::Agent), "w1:p2", "", width),
            ),
            (
                "persona",
                persona(
                    &PersonaView {
                        alias: "claude",
                        draft: "Generic. No specialization.",
                        editing: false,
                        suggestion: Some(&suggestion),
                        working: false,
                        elapsed: 0,
                        notice: "",
                    },
                    width,
                ),
            ),
            (
                "tour",
                tour(&namedrop::tour::current().unwrap(), 0, None, width),
            ),
            (
                "activation",
                message(
                    &["Name this pane", "Activate"],
                    "activate Namedrop",
                    "Namedrop is not active in this session.",
                    Color::Yellow,
                    &[("↵", "activate"), ("esc", "cancel")],
                    width,
                ),
            ),
            (
                "asked-agent",
                message(
                    &["Doctor"],
                    "asked an agent",
                    "Asked @claude to help.",
                    Color::Green,
                    &[("esc", "close")],
                    width,
                ),
            ),
        ]
    }

    fn strip(value: &str) -> String {
        let mut out = String::new();
        let mut chars = value.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                assert_eq!(chars.next(), Some('['));
                for ch in chars.by_ref() {
                    if ch == 'm' {
                        break;
                    }
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn every_screen_has_one_plain_and_painted_layout_and_fits_its_width() {
        for width in [1, 2, 20, 39, 40, 48, 74, 76] {
            for (name, rows) in fixtures(width) {
                assert_eq!(
                    strip(&chrome::render(&rows, true)),
                    chrome::render(&rows, false),
                    "{name} at {width}"
                );
                assert!(
                    rows.iter().all(|row| chrome::width(row) <= width),
                    "{name} at {width}: {}",
                    chrome::render(&rows, false)
                );
            }
        }
    }

    #[test]
    fn manager_pages_account_for_wrapped_rows_and_distinguish_long_names() {
        let addresses: Vec<_> = (0..8)
            .map(|index| address(&format!("test-runner-{index}"), PaneType::Terminal))
            .collect();
        let view = ManageView {
            addresses: &addresses,
            selected: 0,
            notice: "",
            error: None,
            context: "w1",
            page_size: 8,
        };
        let text = chrome::render(&manage(&view, 74), false);
        for index in 0..8 {
            assert!(text.contains(&format!("@test-runner-{index}")), "{text}");
        }
        for width in [12, 40, 74] {
            for selected in 0..8 {
                let (rows, _) = manage_page(&ManageView { selected, ..view }, width, 24);
                assert!(rows.len() <= 24, "{width}: {}", rows.len());
                assert!(rows.iter().all(|row| chrome::width(row) <= width));
            }
        }
        let long = address(
            "a-much-longer-alias-than-the-name-column",
            PaneType::Terminal,
        );
        let text = chrome::render(
            &manage(
                &ManageView {
                    addresses: &[long],
                    ..view
                },
                74,
            ),
            false,
        );
        assert!(text.contains('…'), "{text}");
    }

    #[test]
    fn an_undetected_pane_type_marks_neither_choice() {
        let plain = |kind| chrome::render(&name("x", kind, "", "", 74), false);
        let none = plain(None);
        assert!(!none.contains('❯') && !none.contains('●'), "{none}");
        let agent = plain(Some(PaneType::Agent));
        assert!(agent.contains("❯ ● agent"), "{agent}");
    }

    #[test]
    fn advice_keeps_every_command_character_including_quoted_spaces() {
        let command = "  codex --profile 'team  blue'  ";
        let advice = json!({"steps":[command]});
        let pages = advice_pages(&advice, 40, 24);
        let restored: String = pages
            .iter()
            .flatten()
            .filter_map(|row| {
                if row.first().is_some_and(|span| span.text == "│") {
                    Some(
                        row[2..row.len() - 1]
                            .iter()
                            .filter(|span| span.style.fg == Some(Color::Cyan))
                            .map(|span| span.text.as_str())
                            .collect::<String>(),
                    )
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(restored, command);
    }

    #[test]
    fn shipped_advice_pages_keep_every_step_and_the_footer_visible() {
        let advice: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/tui-app-server.json")).unwrap();
        let pages = advice_pages(&advice, 72, 24);
        assert!(pages.len() > 1);
        let mut text = String::new();
        for rows in pages {
            assert!(rows.len() <= 24);
            let plain = chrome::render(&rows, false);
            assert_eq!(strip(&chrome::render(&rows, true)), plain);
            assert!(
                plain
                    .lines()
                    .next()
                    .unwrap()
                    .starts_with("◆ Namedrop › Name this pane")
            );
            assert!(plain.lines().last().unwrap().contains("esc close"));
            for line in plain.lines() {
                if let Some(body) = line
                    .strip_prefix("│ ")
                    .and_then(|line| line.strip_suffix('│'))
                {
                    text.push_str(body.trim_end());
                }
            }
        }
        for command in advice["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|value| value.as_str())
            .filter(|line| line.starts_with("codex "))
        {
            assert!(text.contains(command), "{command}: {text}");
        }
    }

    #[test]
    fn tour_chrome_fits_every_shipped_page_in_twenty_four_rows() {
        for kind in [namedrop::mux::MuxKind::Herdr, namedrop::mux::MuxKind::Rex] {
            let presentation = namedrop::tour::current_for(kind).unwrap();
            for index in 0..presentation.pages.len() {
                let rows = tour(&presentation, index, None, 72);
                assert!(
                    rows.len() <= 24,
                    "{} page {}: {} rows",
                    presentation.id,
                    index + 1,
                    rows.len()
                );
            }
        }
    }

    #[test]
    fn untrusted_fields_cannot_inject_control_sequences_or_choose_a_color() {
        let mut address = address("reviewer\x1b[31m\u{202e}", PaneType::Agent);
        address.persona = Some("hello\x1b[2Jworld\0".into());
        address.agent_status = Some("working\x1b[31m".into());
        for rows in [
            action(&address, 74),
            manage(
                &ManageView {
                    addresses: &[address],
                    selected: 0,
                    notice: "bad\x1b[2J",
                    error: None,
                    context: "w1",
                    page_size: 8,
                },
                74,
            ),
        ] {
            let plain = chrome::render(&rows, false);
            assert!(!plain.contains('\x1b'), "{plain:?}");
            assert!(!plain.contains('\u{202e}'), "{plain:?}");
            assert!(!plain.contains('\0'), "{plain:?}");
            assert_eq!(strip(&chrome::render(&rows, true)), plain);
        }
    }

    #[test]
    #[ignore = "writes review fixtures to /tmp/nd-tui-render"]
    fn render_naming_fixtures() {
        let directory = std::path::Path::new("/tmp/nd-tui-render");
        std::fs::create_dir_all(directory).unwrap();
        for (name, mut rows) in fixtures(74) {
            assert!(rows.len() <= 24, "{name}: {} rows", rows.len());
            let footer = rows.pop().unwrap();
            rows.resize(23, vec![]);
            rows.push(footer);
            for (extension, color) in [("ansi", true), ("txt", false)] {
                std::fs::write(
                    directory.join(format!("{name}.{extension}")),
                    chrome::render(&rows, color),
                )
                .unwrap();
            }
        }
    }
}
