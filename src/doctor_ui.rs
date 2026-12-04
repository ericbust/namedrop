//! Doctor's structured report, laid out without changing copyable diagnostics.
use crate::popup_chrome::{self as chrome, Color, Row, Style};
use crate::popup_chrome::{exact_wrap, safe_text as safe};
use namedrop::{HealthIssue, HealthReport, HealthSeverity, HealthStatus};

struct Card {
    title: String,
    body: Vec<Row>,
    color: Color,
    meta: String,
}

pub(crate) fn pages(
    report: &HealthReport,
    notice: &str,
    offer_tour: bool,
    width: usize,
    height: usize,
) -> Vec<Vec<Row>> {
    let width = width.min(100);
    if width == 0 || height == 0 {
        return vec![Vec::new()];
    }
    let content_width = chrome::inner_width(width).max(1);
    let mut blocks = Vec::new();
    let issues = report
        .issues
        .iter()
        .filter(|issue| issue.severity != HealthSeverity::Info)
        .count();
    let (title, summary, color) = match report.status {
        HealthStatus::Healthy => (
            "✓ healthy",
            "Namedrop checks passed; runtime hooks remain unverified.".to_owned(),
            Color::Green,
        ),
        HealthStatus::NeedsAttention => (
            "▲ needs attention",
            format!(
                "{issues} {} to fix.",
                if issues == 1 { "issue" } else { "issues" }
            ),
            Color::Yellow,
        ),
        HealthStatus::Unavailable => (
            "✕ unavailable",
            "Namedrop could not complete its health check.".to_owned(),
            Color::Red,
        ),
    };
    let mut verdict = exact_rows(
        &summary,
        content_width,
        Style {
            fg: Some(color),
            bold: true,
            ..Style::default()
        },
    );
    if report.status == HealthStatus::Healthy {
        verdict.extend(exact_rows(
            "Runtime hooks are verified on each agent's next turn.",
            content_width,
            Style {
                dim: true,
                ..Style::default()
            },
        ));
    }
    blocks.push(Card {
        title: title.to_owned(),
        body: verdict,
        color,
        meta: String::new(),
    });
    if !notice.is_empty() {
        blocks.push(Card {
            title: "notice".to_owned(),
            body: exact_rows(notice, content_width, Style::default()),
            color: Color::Yellow,
            meta: String::new(),
        });
    }
    let counts = [
        report.available_agents.to_string(),
        report.available_terminals.to_string(),
        report.waiting_messages.to_string(),
        report.pending_reminders.to_string(),
    ];
    let tiles = chrome::tiles(
        &[
            (&counts[0], "agents", Color::Green),
            (&counts[1], "terminals", Color::Green),
            (
                &counts[2],
                "waiting",
                if report.waiting_messages == 0 {
                    Color::White
                } else {
                    Color::Yellow
                },
            ),
            (
                &counts[3],
                "reminders",
                if report.pending_reminders == 0 {
                    Color::White
                } else {
                    Color::Yellow
                },
            ),
        ],
        width,
    );
    let leading = blocks.remove(0);
    let mut body = chrome::card(
        &leading.title,
        leading.body,
        leading.color,
        &leading.meta,
        width,
        None,
    );
    body.extend(tiles);
    for block in blocks {
        body.extend(chrome::card(
            &block.title,
            block.body,
            block.color,
            &block.meta,
            width,
            None,
        ));
    }
    for issue in report
        .issues
        .iter()
        .filter(|issue| issue.severity != HealthSeverity::Info)
        .chain(
            report
                .issues
                .iter()
                .filter(|issue| issue.severity == HealthSeverity::Info),
        )
    {
        let block = issue_card(issue, content_width);
        body.extend(chrome::card(
            &block.title,
            block.body,
            block.color,
            &block.meta,
            width,
            None,
        ));
    }
    let keys = |paged| {
        let mut keys = Vec::new();
        if paged {
            keys.push(("←→", "page"));
        }
        if issues > 0 {
            keys.push(("a", "ask an agent to help"));
        }
        keys.push(("r", "refresh"));
        if offer_tour {
            keys.push(("t", "tour"));
        }
        keys.push(("esc", "close"));
        keys
    };
    let reserved = usize::from(height >= 5) * (2 + usize::from(offer_tour));
    let mut per_page = height
        .saturating_sub(reserved + chrome::footer_rows(&keys(false), "", width).len())
        .max(1);
    if body.len() > per_page {
        // Counter widths can switch between two labeled rows and one keys-only row.
        per_page = height.saturating_sub(reserved + 2).max(1);
    }
    let count = body.len().div_ceil(per_page).max(1);
    let mut pages = Vec::new();
    for index in 0..count {
        let mut rows = Vec::new();
        if height >= 5 {
            rows.push(chrome::header(
                &["Doctor"],
                vec![chrome::dim(&format!("v{}", env!("CARGO_PKG_VERSION")))],
                width,
            ));
            rows.push(Vec::new());
        }
        rows.extend(body.iter().skip(index * per_page).take(per_page).cloned());
        let page = if count > 1 {
            format!("{} / {count}", index + 1)
        } else {
            String::new()
        };
        let footer = chrome::footer_rows(&keys(count > 1), &page, width);
        while rows.len() + footer.len() + usize::from(offer_tour && height >= 5) < height {
            rows.push(Vec::new());
        }
        if offer_tour && height >= 5 {
            rows.push(chrome::clip(
                &vec![chrome::dim("Press T for the tour.")],
                width,
            ));
        }
        rows.extend(footer);
        rows.truncate(height);
        pages.push(rows);
    }
    pages
}

fn issue_card(issue: &HealthIssue, width: usize) -> Card {
    let info = issue.severity == HealthSeverity::Info;
    let mut body = exact_rows(
        &issue.summary,
        width,
        Style {
            bold: true,
            ..Style::default()
        },
    );
    body.extend(exact_rows(&issue.explanation, width, Style::default()));
    if let Some(diagnostic) = issue.diagnostic.as_object() {
        let targets = diagnostic
            .iter()
            .filter(|(key, value)| {
                (key.ends_with("_id") || matches!(key.as_str(), "runtime" | "path"))
                    && !value.is_null()
            })
            .map(|(key, value)| {
                format!(
                    "{key}={}",
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned)
                )
            })
            .collect::<Vec<_>>();
        if !targets.is_empty() {
            body.extend(exact_rows(
                &format!("Target: {}", targets.join(", ")),
                width,
                Style {
                    dim: true,
                    ..Style::default()
                },
            ));
        }
    }
    if !issue.repair.prompt.is_empty() {
        body.extend(exact_rows(&issue.repair.prompt, width, Style::default()));
    }
    if let Some(command) = &issue.repair.command
        && command
            .iter()
            .all(|argument| !argument.chars().any(char::is_control))
    {
        let command = command
            .iter()
            .map(|argument| format!("'{}'", argument.replace('\'', r#"'"'"'"#)))
            .collect::<Vec<_>>()
            .join(" ");
        body.extend(command_rows(&command, width));
    }
    if let Some(steps) = issue.diagnostic["steps"].as_array() {
        for step in steps.iter().filter_map(serde_json::Value::as_str) {
            if step.starts_with("codex ") || step.starts_with("namedrop ") {
                body.extend(command_rows(step, width));
            } else {
                body.extend(exact_rows(step, width, Style::default()));
            }
        }
    }
    Card {
        title: if info {
            "note".to_owned()
        } else {
            safe(&issue.code)
        },
        body,
        color: match issue.severity {
            HealthSeverity::Info => Color::Blue,
            HealthSeverity::Broken => Color::Red,
            HealthSeverity::Notice | HealthSeverity::Blocked => Color::Yellow,
        },
        meta: String::new(),
    }
}

fn command_rows(command: &str, width: usize) -> Vec<Row> {
    exact_rows(
        &format!("$ {command}"),
        width,
        Style {
            fg: Some(Color::Cyan),
            ..Style::default()
        },
    )
}

fn exact_rows(text: &str, width: usize, style: Style) -> Vec<Row> {
    exact_wrap(&safe(text), width.max(1))
        .into_iter()
        .map(|line| vec![chrome::styled(&line, style)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use unicode_width::UnicodeWidthStr;

    fn healthy() -> HealthReport {
        HealthReport {
            status: HealthStatus::Healthy,
            available_agents: 2,
            available_terminals: 1,
            waiting_messages: 0,
            pending_reminders: 0,
            issues: Vec::new(),
            hook_verification: "unverified".to_owned(),
        }
    }

    fn issue() -> HealthIssue {
        serde_json::from_str(include_str!("../tests/fixtures/tui-doctor-issue.json")).unwrap()
    }

    #[test]
    fn diagnostics_wrap_without_changing_spaces_or_utf8() {
        let text = "日本語  long/path/with spaces  and 'shell quotes'";
        for width in [2, 3, 7, 20, 72] {
            let lines = exact_wrap(text, width);
            assert_eq!(lines.concat(), text);
            assert!(lines.iter().all(|line| line.width() <= width));
        }
    }

    #[test]
    fn doctor_uses_typed_counts_and_retains_every_diagnostic_across_pages() {
        let mut report = healthy();
        report.status = HealthStatus::NeedsAttention;
        report.waiting_messages = 37;
        report.pending_reminders = 19;
        let mut issue = issue();
        issue.explanation = "Repeated  spaces and 日本語 at the exact path. ".repeat(24);
        issue.diagnostic["path"] = json!("/tmp/some exact path");
        report.issues.push(issue.clone());
        let pages = pages(&report, "", false, 74, 24);
        assert!(pages.len() > 1);
        let text = pages
            .iter()
            .map(|rows| chrome::render(rows, false))
            .collect::<Vec<_>>()
            .join("\n");
        for fact in [
            "37",
            "19",
            "ND-SESSION-003",
            "$ namedrop doctor",
            "path=/tmp/some exact path",
        ] {
            assert!(text.contains(fact), "{fact:?}:\n{text}");
        }
        for command in issue.diagnostic["steps"].as_array().unwrap() {
            assert!(
                text.contains(&format!("$ {}", command.as_str().unwrap())),
                "{text}"
            );
        }
        for rows in pages {
            assert_eq!(rows.len(), 24);
            let plain = chrome::render(&rows, false);
            assert!(plain.lines().all(|line| line.width() <= 74));
            assert_eq!(strip_sgr(&chrome::render(&rows, true)), plain);
        }
    }

    #[test]
    fn healthy_unavailable_and_issue_screens_share_the_painted_layout() {
        for status in [
            HealthStatus::Healthy,
            HealthStatus::NeedsAttention,
            HealthStatus::Unavailable,
        ] {
            let mut report = healthy();
            report.status = status;
            if status != HealthStatus::Healthy {
                report.issues.push(issue());
            }
            for rows in pages(&report, "", false, 74, 24) {
                assert_eq!(
                    strip_sgr(&chrome::render(&rows, true)),
                    chrome::render(&rows, false)
                );
            }
        }
    }

    #[test]
    fn doctor_never_emits_untrusted_sgr_or_overflows() {
        let mut report = healthy();
        report.issues.push(issue());
        report.issues[0].explanation = "bad\u{1b}[31m\u{202e}  data".to_owned();
        for width in [1, 2, 9, 28, 39, 40, 74] {
            let pages = pages(&report, "", true, width, 24);
            for rows in pages {
                let plain = chrome::render(&rows, false);
                assert!(!plain.contains('\u{1b}'));
                assert!(!plain.contains('\u{202e}'));
                assert!(
                    plain.lines().all(|line| line.width() <= width),
                    "{width}:\n{plain}"
                );
            }
        }
    }

    #[test]
    fn doctor_keeps_two_variation_selector_emoji_inside_the_border() {
        let mut report = healthy();
        let mut issue = issue();
        issue.summary = "⚠️ repeated ⚠️ diagnostic".into();
        report.issues.push(issue);
        for width in [40, 50, 60, 72, 100] {
            let pages = pages(&report, "", false, width, 24);
            let text: String = pages
                .iter()
                .map(|page| chrome::render(page, false))
                .collect();
            assert_eq!(text.matches("⚠️").count(), 2);
            for rows in pages {
                assert!(rows.iter().all(|row| chrome::width(row) <= width));
                assert_eq!(rows.len(), 24);
                assert!(!chrome::render(&rows, false).ends_with('\n'));
            }
        }
    }

    #[test]
    fn doctor_reserves_wrapped_help_footer_and_uses_the_available_width() {
        let mut report = healthy();
        report.issues.push(issue());
        for width in [50, 60, 72, 84, 100] {
            for rows in pages(&report, "", true, width, 24) {
                let plain = chrome::render(&rows, false);
                assert!(plain.contains("a ask an agent to help"), "{plain}");
                assert!(
                    plain.lines().last().unwrap().contains("esc close"),
                    "{plain}"
                );
                assert_eq!(rows.len(), 24);
                assert!(rows.iter().all(|row| chrome::width(row) <= width));
                assert!(rows.iter().any(|row| chrome::width(row) == width));
            }
        }
    }

    #[test]
    fn doctor_reserves_the_actual_multi_digit_page_counter() {
        let mut report = healthy();
        let mut issue = issue();
        issue.explanation = "copyable diagnostic detail ".repeat(800);
        report.issues.push(issue);
        let pages = pages(&report, "", true, 68, 24);
        assert!(pages.len() >= 10);
        for (index, rows) in pages.iter().enumerate() {
            let plain = chrome::render(rows, false);
            assert_eq!(rows.len(), 24);
            let footer = plain.lines().last().unwrap();
            assert!(footer.contains("esc close"), "{plain}");
            assert!(
                footer.ends_with(&format!("{} / {}", index + 1, pages.len())),
                "{plain}"
            );
        }
    }

    #[test]
    fn doctor_keeps_controls_when_a_large_counter_switches_footer_layout() {
        let mut report = healthy();
        let mut issue = issue();
        issue.severity = HealthSeverity::Info;
        issue.explanation = "abcdefghijklmnopqrst\n".repeat(21_000);
        report.issues.push(issue);
        let pages = pages(&report, "", false, 20, 24);
        assert!(pages.len() >= 1_000);
        for (index, rows) in pages.iter().enumerate() {
            let plain = chrome::render(rows, false);
            let footer = plain.lines().last().unwrap();
            assert!(footer.contains("esc"), "page {}: {plain}", index + 1);
            assert!(footer.ends_with(&format!("{} / {}", index + 1, pages.len())));
        }
    }

    #[test]
    fn doctor_escapes_invisible_formatting_in_every_untrusted_field() {
        for character in [
            '\u{00ad}',
            '\u{061c}',
            '\u{180e}',
            '\u{200b}',
            '\u{200f}',
            '\u{202e}',
            '\u{206a}',
            '\u{feff}',
            '\u{fff9}',
            '\u{e0001}',
        ] {
            let value = format!("before{character}after");
            let mut report = healthy();
            let mut issue = issue();
            issue.summary = value.clone();
            issue.explanation = value.clone();
            issue.repair.prompt = value.clone();
            issue.diagnostic["path"] = json!(value);
            report.issues.push(issue);
            for rows in pages(&report, &value, false, 74, 24) {
                let plain = chrome::render(&rows, false);
                assert!(!plain.contains(character), "{character:?} reached Doctor");
            }
        }
    }

    fn strip_sgr(text: &str) -> String {
        let mut plain = String::new();
        let mut characters = text.chars();
        while let Some(character) = characters.next() {
            if character == '\u{1b}' {
                assert_eq!(characters.next(), Some('['));
                for character in characters.by_ref() {
                    if character == 'm' {
                        break;
                    }
                    assert!(character.is_ascii_digit() || character == ';');
                }
            } else {
                plain.push(character);
            }
        }
        plain
    }

    #[test]
    #[ignore = "writes painted and plain fixture screens for visual review"]
    fn render_doctor_fixtures() {
        let directory = std::path::Path::new("/tmp/nd-tui-render");
        std::fs::create_dir_all(directory).unwrap();
        let mut healthy = healthy();
        let mut note = issue();
        note.severity = HealthSeverity::Info;
        note.summary = "Namedrop's own Claude Code calls run the configured program.".to_owned();
        note.explanation.clear();
        note.repair.prompt.clear();
        note.diagnostic = json!({});
        healthy.issues.push(note);
        let mut attention = healthy.clone();
        attention.issues = vec![issue()];
        attention.status = HealthStatus::NeedsAttention;
        attention.waiting_messages = 3;
        for width in [60, 74, 100] {
            for (name, report) in [("doctor", &healthy), ("doctor-issue", &attention)] {
                let pages = pages(report, "", false, width, 24);
                let suffix = if width == 74 {
                    String::new()
                } else {
                    format!("-{width}")
                };
                for (extension, color) in [("ansi", true), ("txt", false)] {
                    std::fs::write(
                        directory.join(format!("{name}{suffix}.{extension}")),
                        chrome::render(&pages[0], color),
                    )
                    .unwrap();
                }
            }
        }
    }
}
