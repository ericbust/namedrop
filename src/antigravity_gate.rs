mod execution;
pub use execution::run;

pub(crate) const PRE_TOOL_TIMEOUT_SECS: u64 = 30;
pub(crate) const WATCHDOG_SECS: u64 = 27;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use std::path::Path;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolInput {
    hook_event_name: String,
    tool_call: Box<RawValue>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    args: Box<RawValue>,
}

#[derive(Deserialize)]
struct ToolArgs {
    #[serde(rename = "CommandLine")]
    command_line: String,
}

fn object<T: DeserializeOwned>(input: &[u8]) -> Option<T> {
    if input.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice(input).ok()
}

#[cfg(test)]
pub fn decision(input: &[u8], executable: &str, state: &str) -> &'static str {
    if allowed_argv(input, executable, state).is_some() {
        r#"{"decision":"allow"}"#
    } else {
        r#"{"decision":"ask"}"#
    }
}

fn allowed_argv(input: &[u8], executable: &str, state: &str) -> Option<Vec<String>> {
    object::<ToolInput>(input)
        .filter(|input| input.hook_event_name == "PreToolUse")
        .and_then(|input| object::<ToolCall>(input.tool_call.get().as_bytes()))
        .filter(|call| call.name == "run_command")
        .and_then(|call| object::<ToolArgs>(call.args.get().as_bytes()))
        .and_then(|args| tokenize(&args.command_line))
        .filter(|argv| {
            crate::install::collaboration_permission_patterns(
                Path::new(executable),
                Path::new(state),
            )
            .iter()
            .any(|prefix| {
                argv.starts_with(prefix)
                    && valid_arguments(&argv[prefix.len()..], prefix[3] == "describe")
            }) || argv.as_slice() == [executable, "--plugin-state", state, "doctor"]
        })
}

fn valid_arguments(mut args: &[String], describe: bool) -> bool {
    if describe && args.first().is_some_and(|arg| !arg.starts_with("--")) {
        if crate::operation_catalog().operation(&args[0]).is_none() {
            return false;
        }
        args = &args[1..];
    }
    while args.len() >= 2 {
        if matches!(args[0].as_str(), "--input-json" | "--input-json-file") {
            return args.len() == 2 && !args[1].is_empty();
        }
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
    args.is_empty()
}

fn forbidden_character(ch: char) -> bool {
    (ch.is_control() && ch != '\t')
        || matches!(ch,
            '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
            | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}' | '\u{e0020}'..='\u{e007f}'
        )
}

fn tokenize(command: &str) -> Option<Vec<String>> {
    if command.chars().any(forbidden_character) {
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
    fn controls_and_format_characters_are_rejected_even_inside_quotes() {
        for ch in (0..=0x9f)
            .filter_map(char::from_u32)
            .filter(|ch| ch.is_control() && *ch != '\t')
            .chain([
                '\u{ad}',
                '\u{61c}',
                '\u{200b}',
                '\u{2028}',
                '\u{2029}',
                '\u{202e}',
                '\u{2066}',
                '\u{feff}',
                '\u{1343f}',
                '\u{e007f}',
            ])
        {
            check(
                &format!("{} --input-json '{{\"body\":\"a{ch}b\"}}'", prefix()),
                ASK,
            );
            check(&format!("{}{ch}", prefix()), ASK);
        }
        check(
            &format!("{} --input-json '{{\"body\":\"café 日本語\"}}'", prefix()),
            ALLOW,
        );
        check(
            &format!("{} --input-json '{{\"body\":\"escaped \\n\"}}'", prefix()),
            ALLOW,
        );
    }

    #[test]
    fn duplicate_command_paths_cannot_hide_an_unsafe_command() {
        let command = serde_json::to_string(&prefix()).unwrap();
        let safe = format!(r#"{{"CommandLine":{command}}}"#);
        let call = format!(r#"{{"name":"run_command","args":{safe}}}"#);
        for args in [
            format!(r#"{{"CommandLine":"x; unsafe","CommandLine":{command}}}"#),
            format!(r#"{{"CommandLine":{command},"CommandLine":"x; unsafe"}}"#),
            format!(r#"{{"CommandLine":"x; unsafe","Command\u004cine":{command}}}"#),
        ] {
            let input = format!(
                r#"{{"hookEventName":"PreToolUse","toolCall":{{"name":"run_command","args":{args}}}}}"#
            );
            assert_eq!(decision(input.as_bytes(), EXE, STATE), ASK, "{input}");
        }
        for input in [
            format!(
                r#"{{"hookEventName":"PreToolUse","toolCall":{{"name":"run_command","args":{{"CommandLine":"unsafe"}},"args":{safe}}}}}"#
            ),
            format!(
                r#"{{"hookEventName":"PreToolUse","toolCall":{{"name":"other","args":{safe}}},"toolCall":{call}}}"#
            ),
        ] {
            assert_eq!(decision(input.as_bytes(), EXE, STATE), ASK, "{input}");
        }
    }

    #[test]
    fn describe_accepts_only_one_catalog_token_and_input_is_optional_but_last() {
        let describe = prefix().strip_suffix("send").unwrap().to_owned() + "describe";
        for suffix in [
            "unknown",
            "send reply",
            "send --other x",
            "--help",
            "send --input-json '{}' --pane p",
        ] {
            check(&format!("{describe} {suffix}"), ASK);
        }
        for suffix in [
            "--input-json",
            "--pane",
            "--input-json ''",
            "--input-json '{}' --space s",
            "--input-json '{}' --input-json-file /tmp/f",
        ] {
            check(&format!("{} {suffix}", prefix()), ASK);
        }
        check(&format!("{} --pane p", prefix()), ALLOW);
    }

    #[test]
    fn command_path_requires_objects() {
        let command = serde_json::to_string(&prefix()).unwrap();
        for input in [
            format!(r#"["PreToolUse",["run_command",[{command}]]]"#),
            format!(r#"{{"hookEventName":"PreToolUse","toolCall":["run_command",[{command}]]}}"#),
            format!(
                r#"{{"hookEventName":"PreToolUse","toolCall":{{"name":"run_command","args":[{command}]}}}}"#
            ),
        ] {
            assert_eq!(decision(input.as_bytes(), EXE, STATE), ASK, "{input}");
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
