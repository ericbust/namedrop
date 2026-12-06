use serde_json::{Value, value::RawValue};
use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::Path};

#[derive(Default)]
struct Fields(Vec<(String, Box<RawValue>)>);

impl<'de> serde::Deserialize<'de> for Fields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Fields;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a layout object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Fields, M::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    fields.push(entry);
                }
                Ok(Fields(fields))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

impl serde::Serialize for Fields {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

fn raw(text: String) -> Result<Box<RawValue>, String> {
    RawValue::from_string(text).map_err(|e| e.to_string())
}

// The app fingerprints option order, so untouched values retain their text.
pub(super) fn render(original: &str, updated: &Value) -> Result<String, String> {
    let before: Value = serde_json::from_str(original).map_err(|e| e.to_string())?;
    if before == *updated {
        return Ok(original.into());
    }
    if let Some(object) = updated.as_object() {
        let mut fields: Fields = if before.is_object() {
            serde_json::from_str(original).map_err(|e| e.to_string())?
        } else {
            Fields::default()
        };
        fields.0.retain(|(key, _)| object.contains_key(key));
        for (key, value) in &mut fields.0 {
            *value = raw(render(value.get(), &object[key])?)?;
        }
        for (key, value) in object {
            if !fields.0.iter().any(|(existing, _)| existing == key) {
                fields.0.push((
                    key.clone(),
                    serde_json::value::to_raw_value(value).map_err(|e| e.to_string())?,
                ));
            }
        }
        return serde_json::to_string_pretty(&fields).map_err(|e| e.to_string());
    }
    if let Some(array) = updated.as_array() {
        let values: Vec<Box<RawValue>> = if before.is_array() {
            serde_json::from_str(original).map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        let mut output = Vec::new();
        for (index, value) in array.iter().enumerate() {
            let source = if value["id"].is_string() {
                before
                    .as_array()
                    .and_then(|items| items.iter().position(|item| item["id"] == value["id"]))
            } else {
                Some(index)
            };
            output.push(match source.and_then(|index| values.get(index)) {
                Some(source) => raw(render(source.get(), value)?)?,
                None => serde_json::value::to_raw_value(value).map_err(|e| e.to_string())?,
            });
        }
        return serde_json::to_string_pretty(&output).map_err(|e| e.to_string());
    }
    serde_json::to_string(updated).map_err(|e| e.to_string())
}

pub(super) fn wrap(original: &str, wrapper: &Value) -> Result<String, String> {
    let original_fields: Fields = serde_json::from_str(original).map_err(|e| e.to_string())?;
    let mut fields = Fields::default();
    for (key, value) in original_fields.0 {
        if key != "children" && wrapper.get(&key).is_some() {
            fields
                .0
                .push((key.clone(), raw(render(value.get(), &wrapper[&key])?)?));
        }
    }
    for (key, value) in wrapper.as_object().ok_or("Invalid wrapper")? {
        if key == "children" {
            let mut children = vec![raw(render(original, &value[0])?)?];
            for child in value
                .as_array()
                .ok_or("Invalid wrapper children")?
                .iter()
                .skip(1)
            {
                children.push(serde_json::value::to_raw_value(child).map_err(|e| e.to_string())?);
            }
            fields.0.push((
                key.clone(),
                serde_json::value::to_raw_value(&children).map_err(|e| e.to_string())?,
            ));
        } else if !fields.0.iter().any(|(existing, _)| existing == key) {
            fields.0.push((
                key.clone(),
                serde_json::value::to_raw_value(value).map_err(|e| e.to_string())?,
            ));
        }
    }
    serde_json::to_string_pretty(&fields).map_err(|e| e.to_string())
}

pub(super) fn unwrap(original: &str, updated: &Value, moved: &[&str]) -> Result<String, String> {
    let wrapper: Fields = serde_json::from_str(original).map_err(|e| e.to_string())?;
    let children = wrapper
        .0
        .iter()
        .find(|(key, _)| key == "children")
        .ok_or("Missing wrapper children")?;
    let children: Vec<Box<RawValue>> =
        serde_json::from_str(children.1.get()).map_err(|e| e.to_string())?;
    let source = children
        .iter()
        .find(|child| {
            serde_json::from_str::<Value>(child.get()).is_ok_and(|node| node["id"] == updated["id"])
        })
        .ok_or("Missing surviving wrapper child")?;
    let mut child: Fields = serde_json::from_str(source.get()).map_err(|e| e.to_string())?;
    for (key, value) in wrapper.0 {
        if moved.contains(&key.as_str()) {
            if let Some((_, existing)) = child.0.iter_mut().find(|(existing, _)| existing == &key) {
                *existing = value;
            } else {
                child.0.push((key, value));
            }
        }
    }
    render(
        &serde_json::to_string_pretty(&child).map_err(|e| e.to_string())?,
        updated,
    )
}

pub(super) fn write(path: &Path, text: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mode = fs::metadata(path).map_err(|e| e.to_string())?.permissions();
    let temp = path.with_extension(format!(
        "namedrop-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        file.set_permissions(fs::Permissions::from_mode(mode.mode()))
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&temp, path).map_err(|e| e.to_string())
    })();
    let _ = fs::remove_file(temp);
    result
}
