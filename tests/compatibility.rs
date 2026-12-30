use mangayomi_livesync::{crypto::*, protocol::*};
use serde_json::Value;
#[test]
fn go_wire_compatibility() {
    let fixtures: Value = serde_json::from_str(include_str!("go-compatibility.json")).unwrap();
    for case in fixtures["keys"].as_array().unwrap() {
        let key: EntityKey = serde_json::from_value(case["entity"].clone()).unwrap();
        assert_eq!(key.key(), case["hash"].as_str().unwrap());
        assert_eq!(
            String::from_utf8(go_json(&key).unwrap()).unwrap(),
            case["json"].as_str().unwrap()
        );
    }
    let clock = Clock {
        epoch: "epoch".into(),
        key: "secret".into(),
        revision: 42,
        floor: 0,
    };
    for case in fixtures["cursors"].as_array().unwrap() {
        let account = case["account"].as_str().unwrap();
        let token = case["token"].as_str().unwrap();
        assert_eq!(clock.sign(account, "cursor", "42"), token);
        assert_eq!(clock.verify(account, "cursor", token), Some("42".into()));
        assert_eq!(clock.verify("other", "cursor", token), None);
        assert_eq!(clock.verify(account, "snapshot", token), None);
    }
    for case in fixtures["urls"].as_array().unwrap() {
        let raw = case["raw"].as_str().unwrap();
        let expected = case["valid"]
            .as_bool()
            .unwrap()
            .then(|| case["normalized"].as_str().unwrap().to_string());
        assert_eq!(normalize_url(raw), expected, "{raw}");
    }
    let password = "a long password 한글!<>&";
    assert!(check_password(
        password,
        fixtures["password"].as_str().unwrap()
    ));
    assert!(!check_password(
        "wrong",
        fixtures["password"].as_str().unwrap()
    ));
    assert!(check_password(password, &hash_password(password)));
}
#[test]
fn canonical_numbers_and_keys() {
    for s in ["-1", "+1", "01", " 1", "9223372036854775808", ""] {
        assert_eq!(integer(s), None);
    }
    assert_eq!(integer("9223372036854775807"), Some(i64::MAX));
    assert_eq!(integer("0"), Some(0));
    let key = format!("ls2_{}", token());
    assert!(valid_device_key(&key));
    assert!(!valid_device_key(&(key + "=")));
}

#[test]
fn go_setting_boundaries() {
    let fixtures: Value = serde_json::from_str(include_str!("go-compatibility.json")).unwrap();
    for (name, bits) in fixtures["settings"].as_object().unwrap() {
        for (value, bit) in fixtures["setting_values"]
            .as_array()
            .unwrap()
            .iter()
            .zip(bits.as_str().unwrap().bytes())
        {
            assert_eq!(
                mangayomi_livesync::settings::valid_setting(name, value),
                bit == b'1' || (name == "reader.readerNavigationLayout" && value == 6),
                "{name}: {value}"
            );
        }
    }
}
#[test]
fn go_login_ids() {
    let fixtures: Value = serde_json::from_str(include_str!("go-compatibility.json")).unwrap();
    for case in fixtures["logins"].as_array().unwrap() {
        let expected = case["valid"]
            .as_bool()
            .unwrap()
            .then(|| case["normalized"].as_str().unwrap().to_owned());
        assert_eq!(
            mangayomi_livesync::auth::login_id(case["raw"].as_str().unwrap()),
            expected,
            "{}",
            case["raw"]
        );
    }
}

#[test]
fn optional_wire_nulls_follow_go_zero_values() {
    use mangayomi_livesync::sync::SyncRequest;
    let request: SyncRequest =
        serde_json::from_str(r#"{"cursor":null,"library_epoch":null,"groups":null}"#).unwrap();
    assert!(
        request.cursor.is_empty() && request.library_epoch.is_empty() && request.groups.is_empty()
    );
    let request: SyncRequest = serde_json::from_str(
        r#"{"groups":[{"entity":null,"generation":null,"changes":[{"id":null,"value":null}]}]}"#,
    )
    .unwrap();
    assert!(request.groups[0].entity.kind.is_empty());
    assert!(request.groups[0].changes[0].id.is_empty());
    assert_eq!(
        request.groups[0].changes[0].value.as_ref().unwrap().get(),
        "null"
    );
}

#[test]
fn title_reader_settings_match_v0_4_10() {
    use mangayomi_livesync::settings::valid_setting;
    use serde_json::json;
    let hash = hex::encode(digest("source\n/work/1"));
    for group in ["title_ocr", "title_upscale"] {
        let name = format!("{group}.{hash}");
        let value = if group == "title_ocr" {
            json!({"enabled":true,"assistant":true,"source":"ja","target":"ko"})
        } else {
            json!("remote")
        };
        let valid = json!({"source_key":"source","url":"/work/1","value":value});
        assert!(valid_setting(&name, &valid));
        assert!(mangayomi_livesync::value::valid_value(
            "settings",
            &format!("preference.{name}"),
            &json!({"value":valid})
        ));
        let mut wire = valid.clone();
        wire["value"] = Value::Null;
        assert!(valid_setting(&name, &wire));
        wire["value"] = json!(true);
        assert!(!valid_setting(&name, &wire));
        wire = valid.clone();
        wire["url"] = json!("/work/2");
        assert!(!valid_setting(&name, &wire));
        for invalid in [
            Value::Null,
            json!([]),
            json!({}),
            json!({"source_key":"source","url":"/work/1","extra":null}),
        ] {
            assert!(!valid_setting(&name, &invalid));
        }
        for identity in ["", "bad\nsource", "bad\u{0}", &"x".repeat(4097)] {
            wire = valid.clone();
            wire["source_key"] = json!(identity);
            let matching = format!(
                "{group}.{}",
                hex::encode(digest(format!("{identity}\n/work/1")))
            );
            assert!(!valid_setting(&matching, &wire));
        }
    }
}

#[test]
fn browse_layout_validates_order_and_bounds() {
    use mangayomi_livesync::settings::valid_setting;
    use serde_json::json;
    let key = "a".repeat(64);
    let valid = json!({"hideRecent":true,"manga":[],"anime":[],"novel":[key]});
    assert!(valid_setting("browse.layout", &valid));
    for invalid in [
        json!({"hideRecent":"true","manga":[],"anime":[],"novel":[]}),
        json!({"hideRecent":true,"manga":[],"anime":[],"novel":["bad"]}),
        json!({"hideRecent":true,"manga":[],"anime":[],"novel":[key,key]}),
        json!({"hideRecent":true,"manga":[],"anime":[],"novel":[],"extra":true}),
        json!({"hideRecent":true,"manga":(0..1001).map(|n| format!("{n:064x}")).collect::<Vec<_>>(),"anime":[],"novel":[]}),
    ] {
        assert!(!valid_setting("browse.layout", &invalid));
    }
}

#[test]
fn identity_vectors_shared_with_the_app() {
    let text = include_str!("identity-vectors.json");
    assert_eq!(
        hex::encode(digest(text)),
        "79371a19080ea61c6c7fab9e97a2032c45a8bf68dcd3af7493245206f3279bc5",
        "update the app copy and both pinned checksums together"
    );
    let fixtures: Value = serde_json::from_str(text).unwrap();
    let go: Value = serde_json::from_str(include_str!("go-compatibility.json")).unwrap();
    for case in go["urls"].as_array().unwrap() {
        if case["valid"] == true {
            let raw = case["raw"].as_str().unwrap();
            assert_eq!(
                lenient_url(raw).as_deref(),
                case["normalized"].as_str(),
                "{raw}"
            );
        }
    }
    for case in fixtures["cases"].as_array().unwrap() {
        let raw = case["raw"].as_str().unwrap();
        let strict = normalize_url(raw);
        let lenient = lenient_url(raw);
        assert_eq!(strict.as_deref(), case["strict"].as_str(), "{raw}");
        assert_eq!(lenient.as_deref(), case["lenient"].as_str(), "{raw}");
        if let Some(strict) = &strict {
            assert_eq!(lenient.as_ref(), Some(strict), "{raw}");
            assert_eq!(normalize_url(strict).as_ref(), Some(strict), "{raw}");
        }
        let work = |url: &str| EntityKey {
            kind: "work".into(),
            source_key: "s".into(),
            work_url: String::new(),
            url: url.into(),
        };
        if let Some(lenient) = &lenient {
            assert_eq!(lenient_url(lenient).as_ref(), Some(lenient), "{raw}");
            let key = work(lenient);
            assert_eq!(key.opaque(), case["hidden"] == true, "{raw}");
            assert_eq!(key.normalized(true), Some(key.clone()), "{raw}");
        }
        if let Some(stored) = case["app_0_9_445"].as_str().and_then(normalize_url) {
            assert!(!work(&stored).opaque(), "{raw}");
        }
    }
}
