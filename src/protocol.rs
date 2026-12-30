use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::ser::Formatter;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

pub fn digest(s: impl AsRef<[u8]>) -> Vec<u8> {
    Sha256::digest(s).to_vec()
}
pub fn request_hash(id: &str) -> String {
    hex::encode(&digest(id)[..6])
}
pub fn token() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("system random source unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}
pub fn opaque_id(s: &str) -> bool {
    (16..=128).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
pub fn integer(s: &str) -> Option<i64> {
    s.parse::<i64>()
        .ok()
        .filter(|n| *n >= 0 && n.to_string() == s)
}
pub fn valid_device_key(s: &str) -> bool {
    s.strip_prefix("ls2_").is_some_and(|s| {
        s.len() == 43
            && URL_SAFE_NO_PAD
                .decode(s)
                .is_ok_and(|v| v.len() == 32 && URL_SAFE_NO_PAD.encode(v) == s)
    })
}
struct GoFormatter;
impl GoFormatter {
    fn escape<W: ?Sized + Write>(w: &mut W, text: &str) -> io::Result<()> {
        let raw = text.as_bytes();
        let mut start = 0;
        for (i, b) in raw.iter().enumerate() {
            let (escaped, len): (&[u8], usize) = match b {
                b'&' => (b"\\u0026", 1),
                b'<' => (b"\\u003c", 1),
                b'>' => (b"\\u003e", 1),
                0xe2 if raw[i..].starts_with("\u{2028}".as_bytes()) => (b"\\u2028", 3),
                0xe2 if raw[i..].starts_with("\u{2029}".as_bytes()) => (b"\\u2029", 3),
                _ => continue,
            };
            w.write_all(&raw[start..i])?;
            w.write_all(escaped)?;
            start = i + len;
        }
        w.write_all(&raw[start..])
    }
}
impl Formatter for GoFormatter {
    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        Self::escape(w, fragment)
    }
    fn write_raw_fragment<W: ?Sized + Write>(
        &mut self,
        w: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let (mut quoted, mut escaped, mut start) = (false, false, 0);
        for (i, b) in fragment.bytes().enumerate() {
            if quoted {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    quoted = false;
                }
            } else if b == b'"' {
                quoted = true;
            } else if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                Self::escape(w, &fragment[start..i])?;
                start = i + 1;
            }
        }
        Self::escape(w, &fragment[start..])
    }
}
pub fn go_json<T: Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    let mut raw = Vec::with_capacity(128);
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut raw,
        GoFormatter,
    ))?;
    Ok(raw)
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct EntityKey {
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub kind: String,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub source_key: String,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub work_url: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub url: String,
}
impl EntityKey {
    pub fn key(&self) -> String {
        hex::encode(digest(go_json(self).expect("entity serialization")))
    }
}
#[derive(Clone, Debug)]
pub struct Clock {
    pub epoch: String,
    pub key: String,
    pub revision: i64,
    pub floor: i64,
}

// Added to the revision in cursors with more to pull, so that 0.7.30 answers cursor_expired.
// Apps store these cursors: every later version must keep reading them.
pub const PARTIAL: i64 = 1 << 62;

impl Clock {
    pub fn sign(&self, account: &str, purpose: &str, payload: &str) -> String {
        self.seal(go_json(&[account, &self.epoch, purpose, payload]).expect("cursor serialization"))
    }
    fn seal(&self, raw: Vec<u8>) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_bytes()).expect("HMAC key");
        mac.update(&raw);
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(raw),
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }
    pub fn verify(&self, account: &str, purpose: &str, token: &str) -> Option<String> {
        if token.len() > 2048 {
            return None;
        }
        let (raw, sig) = token.split_once('.')?;
        let raw = URL_SAFE_NO_PAD.decode(raw).ok()?;
        let sig = URL_SAFE_NO_PAD.decode(sig).ok()?;
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_bytes()).ok()?;
        mac.update(&raw);
        mac.verify_slice(&sig).ok()?;
        let v: Vec<String> = serde_json::from_slice(&raw).ok()?;
        (v.len() == 4 && v[0] == account && v[1] == self.epoch && v[2] == purpose)
            .then(|| v[3].clone())
    }
    pub fn cursor_at(&self, account: &str, revision: i64) -> String {
        let mut raw = go_json(&[account, &self.epoch, "cursor-v3", &revision.to_string()])
            .expect("cursor serialization");
        raw.insert(1, b' ');
        self.seal(raw)
    }
    pub fn partial_cursor(&self, account: &str, revision: i64) -> String {
        self.sign(account, "cursor-v3", &(revision + PARTIAL).to_string())
    }
    pub fn is_complete(token: &str) -> bool {
        token
            .split_once('.')
            .and_then(|(raw, _)| URL_SAFE_NO_PAD.decode(raw).ok())
            .is_some_and(|raw| raw.starts_with(b"[ "))
    }
    pub fn cursor_v3(&self, account: &str) -> String {
        self.cursor_at(account, self.revision)
    }
    pub fn advance(&mut self) -> crate::engine::Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(crate::engine::Error::Protocol(503, "unavailable"))?;
        Ok(())
    }
}

fn unescape(s: &str, host: bool) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut result = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let code = bytes.get(i + 1..i + 3)?;
            let hi = (code[0] as char).to_digit(16)?;
            let lo = (code[1] as char).to_digit(16)?;
            let c = (hi * 16 + lo) as u8;
            if host && c < 128 && c != b'%' {
                return None;
            }
            result.push(c);
            i += 3;
        } else {
            result.push(bytes[i]);
            i += 1;
        }
    }
    Some(result)
}
fn escaped(bytes: &[u8], allowed: &[u8]) -> String {
    let mut result = String::new();
    for &b in bytes {
        if b.is_ascii_alphanumeric() || allowed.contains(&b) {
            result.push(b as char);
        } else {
            result.push_str(&format!("%{b:02X}"));
        }
    }
    result
}
pub fn normalize_url(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 4096 || raw.contains(['\r', '\n', '\0']) {
        return None;
    }
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        return Some(raw.into());
    }
    let (raw, fragment) = raw
        .split_once('#')
        .map_or((raw, None), |(r, f)| (r, Some(f)));
    if let Some(fragment) = fragment {
        unescape(fragment, false)?;
    }
    if raw.bytes().any(|b| b < 32 || b == 127) {
        return None;
    }
    let (prefix, rest) = if raw.starts_with('/') && !raw.starts_with("//") {
        (String::new(), raw)
    } else {
        let (scheme, rest) = raw.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..end];
        const HOST: &[u8] = b"-_.~!$&'()*+,;=:[]<>\"";
        if authority.is_empty()
            || authority
                .bytes()
                .any(|b| b < 128 && !b.is_ascii_alphanumeric() && !HOST.contains(&b) && b != b'%')
        {
            return None;
        }
        let (host, port) = if authority.starts_with('[') {
            let end = authority.rfind(']')?;
            let tail = &authority[end + 1..];
            let port = if tail.is_empty() {
                ""
            } else {
                tail.strip_prefix(':')?
            };
            let host = &authority[1..end];
            let address = host.split("%25").next()?;
            address.parse::<std::net::Ipv6Addr>().ok()?;
            (
                format!("[{}]", String::from_utf8(unescape(host, true)?).ok()?),
                port,
            )
        } else {
            if authority.contains(['[', ']']) {
                return None;
            }
            let (host, port) = authority.split_once(':').unwrap_or((authority, ""));
            (String::from_utf8(unescape(host, true)?).ok()?, port)
        };
        if host.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port = if (scheme == "http" && port == "80") || (scheme == "https" && port == "443") {
            ""
        } else {
            port
        };
        let port = if port.is_empty() {
            String::new()
        } else {
            format!(":{port}")
        };
        (
            format!(
                "{scheme}://{}{port}",
                escaped(host.to_lowercase().as_bytes(), HOST)
            ),
            &rest[end..],
        )
    };
    let (path, query) = rest
        .split_once('?')
        .map_or((rest, None), |(p, q)| (p, Some(q)));
    let decoded = unescape(path, false)?;
    let path = if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.~$&+,:;=@/!()*'[]%".contains(&b))
    {
        path.to_owned()
    } else {
        escaped(&decoded, b"-_.~$&+,:;=@/")
    };
    Some(format!(
        "{prefix}{path}{}",
        query.map(|q| format!("?{q}")).unwrap_or_default()
    ))
}

pub fn lenient_url(raw: &str) -> Option<String> {
    if let Some(strict) = normalize_url(raw) {
        return Some(strict);
    }
    if raw.is_empty() || raw.len() > 4096 {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut fixed = String::with_capacity(raw.len());
    for (i, c) in raw.char_indices() {
        if c < ' ' || c == '\x7f' || (c == '%' && !starts_escape(bytes, i)) {
            fixed.push_str(&format!("%{:02X}", c as u8));
        } else {
            fixed.push(c);
        }
    }
    if fixed.len() > 4096 {
        return None;
    }
    Some(normalize_url(&fixed).unwrap_or(fixed))
}

fn starts_escape(bytes: &[u8], percent: usize) -> bool {
    bytes
        .get(percent + 1..percent + 3)
        .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
}

fn old_apps_refuse(url: &str) -> bool {
    let bytes = url.as_bytes();
    normalize_url(url).is_none()
        || (0..bytes.len()).any(|i| bytes[i] == b'%' && !starts_escape(bytes, i))
}

impl EntityKey {
    pub fn opaque(&self) -> bool {
        (self.kind == "work" && old_apps_refuse(&self.url))
            || (self.kind == "chapter"
                && (old_apps_refuse(&self.url) || old_apps_refuse(&self.work_url)))
    }
    pub fn normalized(&self, lenient: bool) -> Option<Self> {
        let url = if lenient { lenient_url } else { normalize_url };
        let mut k = self.clone();
        if k.kind.is_empty() {
            k.kind = if k.work_url.is_empty() {
                "work"
            } else {
                "chapter"
            }
            .into();
        }
        match k.kind.as_str() {
            "work" | "chapter" => {
                if k.source_key.is_empty()
                    || k.source_key.len() > 512
                    || k.source_key.contains(['\r', '\n', '\0'])
                {
                    return None;
                }
                k.url = url(&k.url)?;
                if k.kind == "chapter" {
                    k.work_url = url(&k.work_url)?;
                } else if !k.work_url.is_empty() {
                    return None;
                }
            }
            "category" | "settings" => {
                if !k.source_key.is_empty()
                    || !k.work_url.is_empty()
                    || k.url.is_empty()
                    || k.url.len() > 128
                {
                    return None;
                }
                if k.kind == "settings" && k.url != "reader" && k.url != "glitch" {
                    return None;
                }
            }
            _ => return None,
        }
        Some(k)
    }
}

pub fn raw_value<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Box<serde_json::value::RawValue>>, D::Error> {
    Box::<serde_json::value::RawValue>::deserialize(d).map(Some)
}

pub fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

pub fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursors_say_whether_everything_was_received() {
        let c = Clock {
            epoch: "epoch".into(),
            key: "key".into(),
            revision: 9,
            floor: 0,
        };
        let (whole, partial) = (c.cursor_at("account", 7), c.partial_cursor("account", 7));
        let legacy = c.sign("account", "cursor-v3", "7");
        assert!(Clock::is_complete(&whole));
        assert!(!Clock::is_complete(&partial) && !Clock::is_complete(&legacy));
        let read = |token: &str| {
            let n = c.verify("account", "cursor-v3", token)?;
            integer(&n)
        };
        assert_eq!((read(&whole), read(&legacy)), (Some(7), Some(7)));
        assert!(read(&partial).unwrap() > c.revision);
    }
    #[test]
    fn go_json_keeps_the_stored_digest_bytes() {
        fn reference<T: Serialize>(value: &T) -> Vec<u8> {
            let (mut compact, mut quoted, mut escaped) = (String::new(), false, false);
            for c in serde_json::to_string(value).unwrap().chars() {
                if quoted {
                    compact.push(c);
                    if escaped {
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        quoted = false;
                    }
                } else if c == '"' {
                    quoted = true;
                    compact.push(c);
                } else if !matches!(c, ' ' | '\t' | '\r' | '\n') {
                    compact.push(c);
                }
            }
            compact
                .replace('&', "\\u0026")
                .replace('<', "\\u003c")
                .replace('>', "\\u003e")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
                .into_bytes()
        }
        for text in [
            r#"{"b" : [1, 2.50, -0.0, 1E3, null , true],
	"a<&>" : "x < y & z > \"q\" \\ \u2028 \n"}"#,
            "{\"\u{2028}k\u{2029}\" : \"\u{2027}\u{2028}\u{2029}\u{202a} 한글 ☃ 🎴 \\u003c \" }",
            r#" [ "\\" , "\\\" & " , { } , [ ] ] "#,
            r#""""#,
        ] {
            let raw: Box<serde_json::value::RawValue> = serde_json::from_str(text).unwrap();
            assert_eq!(go_json(&raw).unwrap(), reference(&raw), "{text}");
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(go_json(&value).unwrap(), reference(&value), "{text}");
        }
    }
    #[test]
    fn request_hash_matches_fixed_vectors() {
        for (input, expected) in [
            ("", "e3b0c44298fc"),
            ("abc", "ba7816bf8f01"),
            ("r4xT9mQ2vLp8Zj6K0Nc3BdW5YuI1oE7g", "7831f1f40458"),
            ("AAECAwQFBgcICQoLDA0ODxAREhMUFRYX", "bffcb3cc4ae9"),
            ("한국어/テスト/batch_42", "72b65126998e"),
        ] {
            assert_eq!(request_hash(input), expected, "input={input:?}");
        }
        assert_eq!(request_hash("x").len(), 12);
        assert!(request_hash("x").chars().all(|c| c.is_ascii_hexdigit()));
    }
}
