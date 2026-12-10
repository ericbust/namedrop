use serde_json::Value;
use std::path::Path;

pub fn decision(input: &[u8], executable: &str, state: &str) -> &'static str {
    let allowed = serde_json::from_slice::<Value>(input)
        .ok()
        .filter(|input| {
            input["hookEventName"] == "PreToolUse" && input["toolCall"]["name"] == "run_command"
        })
        .and_then(|input| {
            let command = input["toolCall"]["args"]["CommandLine"].as_str()?;
            tokenize(command)
        })
        .is_some_and(|argv| {
            crate::install::collaboration_permission_patterns(
                Path::new(executable),
                Path::new(state),
            )
            .iter()
            .any(|prefix| argv.starts_with(prefix) && valid_arguments(&argv[prefix.len()..]))
        });
    if allowed {
        r#"{"decision":"allow"}"#
    } else {
        r#"{"decision":"ask"}"#
    }
}

fn valid_arguments(mut args: &[String]) -> bool {
    while args.len() > 2 {
        if !matches!(
            args[0].as_str(),
            "--endpoint"
                | "--space"
                | "--pane"
                | "--herdr-socket"
                | "--herdr-workspace"
                | "--herdr-pane"
        ) || args[1].is_empty()
        {
            return false;
        }
        args = &args[2..];
    }
    args.len() == 2
        && matches!(args[0].as_str(), "--input-json" | "--input-json-file")
        && !args[1].is_empty()
}

fn tokenize(command: &str) -> Option<Vec<String>> {
    if command.contains(['\n', '\r', '\0']) {
        return None;
    }
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut argv = Vec::new();
    while i < bytes.len() {
        if matches!(bytes[i], b' ' | b'\t') {
            i += 1;
            continue;
        }
        let mut word = String::new();
        if bytes[i] == b'\'' {
            loop {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i == bytes.len() || (i > start && bytes[i - 1] == b'\\') {
                    return None;
                }
                word.push_str(&command[start..i]);
                i += 1;
                if bytes[i..].starts_with(b"\"'\"'") {
                    word.push('\'');
                    i += 3;
                } else {
                    break;
                }
            }
        } else {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&bytes[i]))
            {
                i += 1;
            }
            if i == start {
                return None;
            }
            word.push_str(&command[start..i]);
        }
        if i < bytes.len() && !matches!(bytes[i], b' ' | b'\t') {
            return None;
        }
        argv.push(word);
    }
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const EXE: &str = "/Users/A B/name'drop";
    const STATE: &str = "/state path";
    fn check(command: &str, expected: &str) {
        let input = json!({"hookEventName":"PreToolUse", "toolCall":{"name":"run_command","args":{"CommandLine":command}}});
        assert_eq!(
            decision(input.to_string().as_bytes(), EXE, STATE),
            expected,
            "{command}"
        );
    }
    const ALLOW: &str = r#"{"decision":"allow"}"#;
    const ASK: &str = r#"{"decision":"ask"}"#;
    fn prefix() -> String {
        format!(
            "{} --plugin-state {} send",
            crate::install::shell_single_quote(EXE),
            crate::install::shell_single_quote(STATE)
        )
    }
    #[test]
    fn all_collaboration_operations_accept_only_literal_inputs_and_locations() {
        for argv in
            crate::install::collaboration_permission_patterns(Path::new(EXE), Path::new(STATE))
        {
            let prefix = argv
                .iter()
                .map(|s| crate::install::shell_single_quote(s))
                .collect::<Vec<_>>()
                .join(" ");
            for input in [
                "--input-json '{}'".to_owned(),
                "--input-json-file '/tmp/input file.json'".to_owned(),
                format!(
                    "--input-json {}",
                    crate::install::shell_single_quote(
                        &json!({"body":"; | > $( ) ` ' \" \\ text"}).to_string()
                    )
                ),
            ] {
                check(&format!("{prefix} {input}"), ALLOW);
                check(
                    &format!(
                        "\t {prefix}\t--endpoint 'rex:/tmp/s' --space 's' --pane 'p' {input} \t"
                    ),
                    ALLOW,
                );
            }
        }
    }
    #[test]
    fn shell_syntax_and_unbound_commands_use_normal_policy() {
        let command = format!("{} --input-json '{{}}'", prefix());
        for suffix in [
            "; x",
            " && x",
            " || x",
            " | x",
            " $(x)",
            " `x`",
            " \"$(x)\"",
            " > f",
            " < f",
            " 2>&1",
            "\n",
            "\r",
            " &",
            " \\x",
            " *",
            " ?",
            " [x]",
            " ~",
            " #x",
            " !x",
            " {x}",
            " (x)",
            " --input-json '{}'",
            " '--input-json' '\\'",
        ] {
            check(&format!("{command}{suffix}"), ASK);
        }
        for input in [
            "$(x)",
            "`x`",
            "\"$(x)\"",
            "'\\'",
            "'a'bare",
            "bare'a'",
            "'a'\"b\"",
            "'unterminated",
            "",
            "'line\nbreak'",
        ] {
            check(&format!("{} --input-json {input}", prefix()), ASK);
        }
        for command in [
            command.replace("send", "deactivate"),
            command.replace("--plugin-state", "--wrong-state"),
            command.replace(STATE, "/wrong"),
            command.replace("/Users/A B", "/Users/else"),
            format!("X=1 {command}"),
            format!(
                "/Users/A B/namedrop --plugin-state '{}' send --input-json '{{}}'",
                STATE
            ),
            prefix(),
            format!("{} --other x --input-json '{{}}'", prefix()),
        ] {
            check(&command, ASK);
        }
    }
    #[test]
    fn tokenizer_accepts_bare_words_tabs_and_only_the_apostrophe_idiom() {
        assert_eq!(
            tokenize(" /bin/namedrop\t--plugin-state /s send --input-json '{}' ").unwrap(),
            [
                "/bin/namedrop",
                "--plugin-state",
                "/s",
                "send",
                "--input-json",
                "{}"
            ]
        );
        assert_eq!(tokenize("'it'\"'\"'s'"), Some(vec!["it's".to_owned()]));
        for ch in ";&|<>$`(){}*?[]~#!\\\n\r\"".chars() {
            assert!(tokenize(&format!("a{ch}b")).is_none(), "{ch}");
        }
    }
    #[test]
    fn malformed_or_unrelated_payloads_always_ask() {
        for input in [
            "",
            "null",
            "{}",
            "[]",
            "garbage",
            r#"{"hookEventName":"Stop"}"#,
            r#"{"hookEventName":"PreToolUse","toolCall":{"name":"other","args":{"CommandLine":"ls"}}}"#,
        ] {
            assert_eq!(decision(input.as_bytes(), EXE, STATE), ASK);
        }
    }
}
