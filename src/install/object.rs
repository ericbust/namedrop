use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::value::RawValue;
use std::fmt;

/// Preserve member order and unrelated JSON bytes only at the settings boundary.
#[derive(Clone, Default)]
pub(super) struct OrderedObject(Vec<(String, Box<RawValue>)>);
impl OrderedObject {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn pretty(&self) -> Result<String, String> {
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        let mut result = String::new();
        let mut chars = text.chars().peekable();
        let mut depth = 0usize;
        let mut quoted = false;
        let mut escaped = false;
        let mut previous = None;
        while let Some(ch) = chars.next() {
            if quoted {
                result.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quoted = false;
                }
                continue;
            }
            if ch.is_ascii_whitespace() {
                continue;
            }
            match ch {
                '"' => {
                    quoted = true;
                    result.push(ch);
                }
                '{' | '[' => {
                    result.push(ch);
                    depth += 1;
                    if !matches!(
                        chars.clone().find(|c| !c.is_ascii_whitespace()),
                        Some('}' | ']')
                    ) {
                        result.push('\n');
                        result.push_str(&"  ".repeat(depth));
                    }
                }
                '}' | ']' => {
                    depth -= 1;
                    if !matches!(previous, Some('{' | '[')) {
                        result.push('\n');
                        result.push_str(&"  ".repeat(depth));
                    }
                    result.push(ch);
                }
                ',' => {
                    result.push_str(",\n");
                    result.push_str(&"  ".repeat(depth));
                }
                ':' => result.push_str(": "),
                _ => result.push(ch),
            }
            previous = Some(ch);
        }
        Ok(result)
    }

    pub fn get(&self, key: &str) -> Option<&RawValue> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_ref())
    }
    pub fn remove(&mut self, key: &str) -> Option<Box<RawValue>> {
        let at = self.0.iter().position(|(name, _)| name == key)?;
        Some(self.0.remove(at).1)
    }
    pub fn set(&mut self, key: &str, value: &impl Serialize) -> Result<(), String> {
        let value = serde_json::value::to_raw_value(value).map_err(|error| error.to_string())?;
        if let Some((_, entry)) = self.0.iter_mut().find(|(name, _)| name == key) {
            *entry = value;
        } else {
            self.0.push((key.to_owned(), value));
        }
        Ok(())
    }
}
impl Serialize for OrderedObject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}
impl<'de> Deserialize<'de> for OrderedObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = OrderedObject;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if entries.iter().any(|(name, _)| name == &key) {
                        return Err(serde::de::Error::custom("duplicate object key"));
                    }
                    entries.push((key, value));
                }
                Ok(OrderedObject(entries))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}
