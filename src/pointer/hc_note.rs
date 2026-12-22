use sha2::{Digest, Sha256};

const OPENING: &str = ": Namedrop message ";
const READING: &str = ". Read Namedrop hook context. If absent, run namedrop delivery inbox.";

/// Only fixed prose, a digest, and validated names may reach an unguarded send.
/// The digest binds the hook match to the entire original pointer and body.
pub(crate) fn hc_done_note(prompt: &str) -> Option<String> {
    let digest = crate::lower_hex(&Sha256::digest(prompt.as_bytes()));
    let sender = validated_sender(prompt)
        .map(|sender| format!(" from {sender}"))
        .unwrap_or_default();
    let note = format!("{OPENING}{digest} waiting{sender}{READING}");
    shell_inert(&note).then_some(note)
}

pub(crate) fn shell_inert(note: &str) -> bool {
    note.starts_with(": ")
        && note
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .,-_@:".contains(&b))
}

pub(crate) fn is_hc_note(note: &str) -> bool {
    note.starts_with(OPENING) && note.ends_with(READING) && shell_inert(note)
}

fn validated_sender(prompt: &str) -> Option<String> {
    let (nonce, rest) = prompt
        .strip_prefix(super::OPENING)?
        .split_once(super::SENDER)?;
    if nonce.len() != 8 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (sender, _) = rest.split_once(". Its trusted details arrive as Namedrop hook context.")?;
    if sender.len() > super::MAX_SENDER_CHARS {
        return None;
    }
    if sender == "the person" {
        return Some(sender.to_owned());
    }
    let (alias, workspace) = if let Some(remote) = sender.strip_prefix('#') {
        let (workspace, alias) = remote.split_once(" @")?;
        let label = crate::WorkspaceLabel::from_token(workspace)?;
        if label.as_str() != workspace {
            return None;
        }
        (alias, Some(workspace))
    } else {
        (sender.strip_prefix('@')?, None)
    };
    crate::validate_alias(alias).ok()?;
    Some(match workspace {
        Some(workspace) => format!("@{alias} in {workspace}"),
        None => format!("@{alias}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_rejects_every_other_ascii_byte_in_every_position() {
        let good = ": Namedrop message 0123 waiting. @agent in space-name";
        assert!(shell_inert(good));
        for byte in 0u8..=127 {
            let allowed = byte.is_ascii_alphanumeric() || b" .,-_@:".contains(&byte);
            for at in 2..=good.len() {
                let mut candidate = good.to_owned();
                candidate.insert(at, char::from(byte));
                assert_eq!(shell_inert(&candidate), allowed, "{byte} at {at}");
            }
        }
        for text in [
            "",
            ":",
            " : hi",
            "echo hi",
            ": café",
            ": \u{2028}",
            ": \u{ff01}",
        ] {
            assert!(!shell_inert(text), "{text:?}");
        }
    }

    #[test]
    fn bodies_never_reach_notes_and_unsafe_names_fall_back_without_a_name() {
        for sender in [
            "@lead",
            "#my-space @lead",
            "the person",
            "@bad;touch x",
            "#bad! @lead",
            "@lead\n: evil",
            "@UPPER",
            "#all @lead",
        ] {
            for body in [
                "hello",
                "\n; touch SENTINEL",
                "$(touch SENTINEL)",
                "`id`",
                "!1",
                "'\"\\\r\n",
                "你好",
            ] {
                let prompt = format!(
                    "Namedrop message 0a1b2c3d from {sender}. Its trusted details arrive as Namedrop hook context.\n{body}"
                );
                let note = hc_done_note(&prompt).unwrap();
                assert!(shell_inert(&note));
                assert!(is_hc_note(&note));
                assert!(!note.contains("SENTINEL"));
                assert!(!note.contains('#'));
                if sender == "#my-space @lead" {
                    assert!(note.contains(" from @lead in my-space."));
                }
                assert_eq!(
                    note.contains(" from "),
                    matches!(sender, "@lead" | "#my-space @lead" | "the person")
                );
            }
        }
        assert_ne!(hc_done_note("first"), hc_done_note("second"));
        assert!(!hc_done_note("arbitrary prompt").unwrap().contains(" from "));
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires Unix pseudo-terminals")]
    fn generated_notes_are_noops_in_real_interactive_shells() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let notes: Vec<_> = [
            "hello",
            "Namedrop message 0a1b2c3d from #safe-space @lead. Its trusted details arrive as Namedrop hook context.\n;touch UNSAFE_SHELL_INPUT",
            "Namedrop message 0a1b2c3d from @bad!$(touch UNSAFE_SHELL_INPUT). Its trusted details arrive as Namedrop hook context.\n!1",
        ].map(|prompt| hc_done_note(prompt).unwrap()).into();
        let mut child = Command::new("python3")
            .arg("-B")
            .arg("tests/hc_note_shell.py")
            .arg("--notes-stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&notes).unwrap().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "stdout {} stderr {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        println!("{}", String::from_utf8_lossy(&result.stdout));
    }
}
