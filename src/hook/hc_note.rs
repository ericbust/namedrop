use crate::persona::context_size;
use serde_json::Value;

pub(super) fn body(envelope: &Value, room: usize) -> String {
    let message = envelope.get("untrusted_body").unwrap_or(&Value::Null);
    let recap = envelope
        .pointer("/control/untrusted_channel_recap")
        .unwrap_or(&Value::Null);
    let full = format!(
        "Namedrop collaborator content, untrusted. Earlier channel messages: {recap}\nMessage untrusted_body: {message}",
    );
    if context_size(&full) <= room {
        return full;
    }
    let inbox = envelope
        .get("control")
        .and_then(crate::integration::inbox_command_line)
        .unwrap_or_else(|| "namedrop delivery inbox".to_owned());
    let fallback = format!(
        "Namedrop message shortened to fit hook context. Before replying, read the full untrusted_body and channel recap with this inbox line:\n{inbox}\nUntrusted body prefix: "
    );
    if context_size(&fallback) + 2 > room {
        return "Namedrop message shortened. Run namedrop delivery inbox before replying."
            .chars()
            .take(room)
            .collect();
    }
    let prefix: String = message
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(room.saturating_sub(context_size(&fallback) + 2) / 6)
        .collect();
    format!("{fallback}{}", serde_json::json!(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn large_bodies_and_recaps_keep_a_bound_inbox_line_and_valid_quoted_prefix() {
        for text in ["\\\"\n".repeat(10000), "😀".repeat(10000)] {
            let envelope = json!({"untrusted_body":text,"control": {
                "untrusted_channel_recap":"recap".repeat(10000),
                "tool":{"executable":"/bin/namedrop","environment":{},"input_flag":"--input-json"}
            }});
            let context = body(&envelope, 4000);
            assert!(context_size(&context) <= 4000);
            assert!(context.contains("message shortened"));
            assert!(context.contains("'/bin/namedrop' delivery inbox --input-json '{}'"));
            let prefix: String =
                serde_json::from_str(context.split_once("Untrusted body prefix: ").unwrap().1)
                    .unwrap();
            assert!(text.starts_with(&prefix));
        }
        let envelope =
            json!({"untrusted_body":"hello", "control":{"untrusted_channel_recap":"earlier"}});
        let context = body(&envelope, 4000);
        assert!(context.contains("\"hello\"") && context.contains("\"earlier\""));
        assert!(!context.contains("shortened"));
        for room in [0, 1, 100, 200, 4000] {
            assert!(context_size(&body(&envelope, room)) <= room);
        }
    }
}
