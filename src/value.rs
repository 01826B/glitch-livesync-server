use crate::{protocol::integer, settings::valid_setting};
use serde_json::Value;
pub fn valid_value(kind: &str, field: &str, value: &Value) -> bool {
    if serde_json::to_vec(value).map_or(true, |raw| raw.len() > 131072) {
        return false;
    }
    if (kind == "chapter" && field == "bookmark") || (kind == "work" && field == "favorite") {
        return value.is_boolean();
    }
    if kind == "work" && field == "categories" {
        return value.as_array().is_some_and(|l| {
            l.len() <= 100
                && l.iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 128))
        });
    }
    if kind == "work" && field == "cover" {
        return value.as_str().is_some_and(|s| {
            s.len() <= 98304
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
        });
    }
    let Some(obj) = value.as_object() else {
        return false;
    };
    let types: &[(&str, &str)] = match (kind, field) {
        ("work", "metadata") => &[
            ("name", "s"),
            ("image_url", "s"),
            ("description", "s"),
            ("author", "s"),
            ("artist", "s"),
            ("status", "n"),
            ("item_type", "s"),
            ("genres", "list"),
            ("source_id", "s"),
            ("source_name", "s"),
            ("source_lang", "s"),
            ("source_repo", "s"),
            ("date_added", "s"),
        ],
        ("chapter", "metadata") => &[
            ("name", "s"),
            ("date_upload", "s"),
            ("scanlator", "s"),
            ("thumbnail_url", "s"),
            ("description", "s"),
        ],
        ("category", "metadata") => &[
            ("name", "s"),
            ("position", "n"),
            ("hidden", "b"),
            ("update", "b"),
            ("item_type", "s"),
        ],
        ("work", "history") if obj.len() == 2 => &[("chapter_url", "s"), ("at", "s")],
        ("chapter", "history") if obj.len() == 2 => &[("at", "s"), ("reading_seconds", "n")],
        ("chapter", "read_state")
            if obj.len() == 2
                && value["generation"]
                    .as_str()
                    .and_then(integer)
                    .is_some_and(|n| n >= 1) =>
        {
            &[("read", "b"), ("generation", "s")]
        }
        ("chapter", "progress")
            if obj.len() == 3
                && ["page", "milliseconds", "text"]
                    .contains(&value["kind"].as_str().unwrap_or("")) =>
        {
            let (Some(position), Some(total)) =
                (value["position"].as_f64(), value["total"].as_f64())
            else {
                return false;
            };
            if total != 0. && position > total {
                return false;
            }
            &[("kind", "s"), ("position", "n"), ("total", "n")]
        }
        ("settings", field) if obj.len() == 1 && obj.contains_key("value") => {
            let Some(name) = field.strip_prefix("preference.") else {
                return false;
            };
            match name {
                "reader_mode" | "reader_direction" | "scale_type"
                    if value["value"].as_f64().is_some_and(|n| n <= 10.) =>
                {
                    &[("value", "n")]
                }
                "show_page_number"
                | "smooth_page_transition"
                | "sni_fragmentation"
                | "ignore_certificate_errors" => &[("value", "b")],
                _ => return valid_setting(name, &value["value"]),
            }
        }
        _ => return false,
    };
    !obj.is_empty()
        && obj.iter().all(
            |(k, v)| match types.iter().find(|(key, _)| *key == k).map(|(_, t)| *t) {
                Some("s") => v
                    .as_str()
                    .is_some_and(|s| s.len() <= 32768 && !s.contains('\0')),
                Some("b") => v.is_boolean(),
                Some("n") => v
                    .as_f64()
                    .is_some_and(|n| (0.0..=9007199254740991.).contains(&n) && n.fract() == 0.),
                Some("list") => v.as_array().is_some_and(|l| {
                    l.len() <= 100 && l.iter().all(|v| v.as_str().is_some_and(|s| s.len() <= 256))
                }),
                _ => false,
            },
        )
}

#[cfg(test)]
mod tests {
    use super::valid_value;
    use serde_json::json;

    #[test]
    fn work_cover_is_bounded_base64_or_empty() {
        assert!(valid_value("work", "cover", &json!("")));
        assert!(valid_value("work", "cover", &json!("/9j/4AAQ==")));
        assert!(!valid_value("work", "cover", &json!("not base64!")));
        assert!(!valid_value("work", "cover", &json!({"data": "/9j/"})));
        assert!(!valid_value("work", "cover", &json!("A".repeat(98305))));
        assert!(!valid_value("chapter", "cover", &json!("/9j/")));
    }
}
