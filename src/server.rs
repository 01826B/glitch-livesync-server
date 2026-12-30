use crate::{
    engine::{Error, Result},
    protocol::{digest, valid_device_key},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::{
    collections::{HashMap, hash_map::Entry},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, broadcast};

#[derive(Clone)]
pub struct Server {
    pub db: PgPool,
    pub origin: String,
    pub(crate) usage: Arc<crate::usage::Usage>,
    pub dummy: String,
    pub(crate) rotation: String,
    pub hashes: Arc<Semaphore>,
    pub replacements: Arc<Semaphore>,
    pub live: LiveHub,
    pub live_counts: Arc<Mutex<HashMap<String, usize>>>,
    pub traffic: crate::traffic::Traffic,
    pub(crate) quiet: Arc<Mutex<QuietMap>>,
    pub trusted_proxies: Vec<(IpAddr, u8)>,
    pub(crate) replaced: Arc<Mutex<HashMap<String, Instant>>>,
}
pub(crate) type QuietMap = HashMap<(String, String, &'static str), QuietEntry>;
pub(crate) struct QuietEntry {
    pub count: u64,
    pub started: Instant,
    pub last: Instant,
    pub login: String,
    pub ip: String,
    pub ua: String,
    pub cursor_rev: String,
}
#[derive(Clone, Debug, Default)]
pub struct LiveEvent {
    pub account: String,
    pub device: String,
    pub cursor: String,
    pub close: bool,
    pub data: Option<Arc<LiveData>>,
}
#[derive(Debug)]
pub struct LiveData {
    pub full: Option<String>,
    pub progress: Option<String>,
    pub fields: Option<String>,
    pub hidden: bool,
}

#[derive(Clone, Default)]
pub struct LiveHub(Arc<Mutex<HashMap<String, std::sync::Weak<broadcast::Sender<LiveEvent>>>>>);
pub struct LiveSubscription {
    hub: LiveHub,
    account: String,
    sender: Arc<broadcast::Sender<LiveEvent>>,
    pub receiver: broadcast::Receiver<LiveEvent>,
}
impl LiveHub {
    pub fn subscribe(&self, account: &str) -> LiveSubscription {
        let mut accounts = self.0.lock().unwrap();
        let sender = accounts
            .get(account)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| Arc::new(broadcast::channel(64).0));
        accounts.insert(account.into(), Arc::downgrade(&sender));
        let receiver = sender.subscribe();
        LiveSubscription {
            hub: self.clone(),
            account: account.into(),
            sender,
            receiver,
        }
    }
    pub fn send(&self, event: LiveEvent) {
        let accounts = self.0.lock().unwrap();
        if event.account.is_empty() && event.close {
            for sender in accounts.values().filter_map(std::sync::Weak::upgrade) {
                let _ = sender.send(event.clone());
            }
        } else if let Some(sender) = accounts
            .get(&event.account)
            .and_then(std::sync::Weak::upgrade)
        {
            let _ = sender.send(event);
        }
    }
}
impl Drop for LiveSubscription {
    fn drop(&mut self) {
        let mut accounts = self.hub.0.lock().unwrap();
        if Arc::strong_count(&self.sender) == 1 {
            accounts.remove(&self.account);
        }
    }
}
#[derive(Clone, Debug)]
pub struct Principal {
    pub account: String,
    pub device: String,
    pub email: String,
    pub admin: bool,
    pub web: bool,
    pub device_key: bool,
    pub token: String,
}
pub struct Context {
    pub headers: HeaderMap,
    pub path: String,
    pub method: String,
    pub query: String,
    pub ip: String,
    pub body: Body,
    pub response_headers: HeaderMap,
    pub upgrade: Option<axum::extract::ws::WebSocketUpgrade>,
    pub received: u64,
    pub principal: Option<(String, String, String)>,
    pub started: Instant,
    pub request_id: String,
    pub detail: String,
    pub silent: bool,
    pub cursor_rev: String,
}
impl Context {
    pub fn lenient(&self) -> bool {
        self.feature("lenient_identity")
    }
    pub fn feature(&self, name: &str) -> bool {
        self.header("x-live-sync-features")
            .split(',')
            .any(|f| f.trim() == name)
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
    pub fn web(&self) -> bool {
        self.path.starts_with("/api/live/v3/web/")
    }
    pub fn cookie(&self, name: &str) -> String {
        self.header("cookie")
            .split(';')
            .filter_map(|p| p.trim().split_once('='))
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    }
    pub async fn decode<T: DeserializeOwned>(&mut self, limit: usize, gzip: bool) -> Result<T> {
        const INVALID: Error = Error::Protocol(400, "invalid_request");
        const TOO_LARGE: Error = Error::Protocol(413, "request_too_large");
        let encoding = self.header("content-encoding").to_owned();
        if gzip && !encoding.is_empty() && encoding != "gzip" {
            return Err(Error::Protocol(415, "invalid_encoding"));
        }
        let body = std::mem::replace(&mut self.body, Body::empty());
        let bytes = tokio::time::timeout(Duration::from_secs(15), to_bytes(body, limit))
            .await
            .map_err(|_| INVALID)?
            .map_err(|_| if gzip { TOO_LARGE } else { INVALID })?;
        self.received += bytes.len() as u64;
        let bytes = if gzip && encoding == "gzip" {
            crate::storage::unpack(&bytes, limit).map_err(|e| {
                if e.to_string() == "decompressed data too large" {
                    TOO_LARGE
                } else {
                    INVALID
                }
            })?
        } else {
            bytes.to_vec()
        };
        let null = bytes
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .eq(*b"null");
        serde_json::from_slice(if null { b"{}" } else { &bytes }).map_err(|_| INVALID)
    }
    pub fn retry(&mut self, n: &str) {
        self.response_headers
            .insert("retry-after", n.parse().unwrap());
    }
    pub fn log(&mut self, k: &str, v: impl std::fmt::Display) {
        debug_assert!(
            !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "ctx.log key must be ascii_alphanumeric or `_`: {k:?}"
        );
        self.detail.push(' ');
        self.detail.push_str(k);
        self.detail.push('=');
        self.detail.extend(v.to_string().chars().map(log_char));
    }
}
pub fn json_response(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}
impl Server {
    pub fn new(db: PgPool, origin: String) -> Self {
        let limit = (db.options().get_max_connections() / 2).clamp(1, 2) as usize;
        Self {
            db,
            origin,
            usage: Default::default(),
            dummy: crate::crypto::hash_password(&crate::protocol::token()),
            rotation: crate::protocol::token(),
            hashes: Arc::new(Semaphore::new(4)),
            replacements: Arc::new(Semaphore::new(limit)),
            live: LiveHub::default(),
            live_counts: Default::default(),
            traffic: Default::default(),
            quiet: Default::default(),
            trusted_proxies: Vec::new(),
            replaced: Default::default(),
        }
    }
    pub fn flush_quiet(&self, age_s: u64) {
        for line in drain_quiet(&mut self.quiet.lock().unwrap(), Instant::now(), age_s) {
            eprintln!("{line}");
        }
    }
    pub fn router(self) -> Router {
        Router::new().fallback(handle).with_state(Arc::new(self))
    }
    pub fn cookie_name(&self) -> &str {
        if self.origin.starts_with("https:") {
            "__Host-live_sync"
        } else {
            "live_sync"
        }
    }
    pub fn cookie(&self, ctx: &mut Context, token: &str) {
        let age = if token.is_empty() { 0 } else { 90 * 24 * 3600 };
        self.set_cookie(ctx, self.cookie_name(), token, age);
    }
    pub(crate) fn set_cookie(&self, ctx: &mut Context, name: &str, value: &str, age: u32) {
        let secure = if self.origin.starts_with("https:") {
            "; Secure"
        } else {
            ""
        };
        let value =
            format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}");
        ctx.response_headers
            .append("set-cookie", value.parse().unwrap());
    }
    pub(crate) fn redirect(&self, path: &str) -> Response {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [("location", format!("{}{path}", self.origin))],
        )
            .into_response()
    }
    pub async fn rate(&self, ctx: &mut Context, label: &str, limit: i32) -> Result<()> {
        let count:i32=sqlx::query_scalar("INSERT INTO rate_limits(key,count,until_at) VALUES($1,1,now()+interval '15 minutes') ON CONFLICT(key) DO UPDATE SET count=CASE WHEN rate_limits.until_at < now() THEN 1 ELSE rate_limits.count+1 END, until_at=CASE WHEN rate_limits.until_at < now() THEN now()+interval '15 minutes' ELSE rate_limits.until_at END RETURNING count").bind(digest(label)).fetch_one(&self.db).await?;
        if count > limit {
            ctx.retry("900");
            return Err(Error::Protocol(429, "rate_limited"));
        }
        Ok(())
    }
    pub async fn credential_gate(
        &self,
        ctx: &mut Context,
        email: &str,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.rate(ctx, &format!("auth-ip:{}", ctx.ip), 100).await?;
        self.rate(ctx, &format!("auth-email:{email}"), 20).await?;
        self.hashes
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Protocol(503, "busy"))
    }
    pub async fn authenticate(&self, ctx: &mut Context) -> Result<Principal> {
        let web = ctx.web();
        let token = if web {
            ctx.cookie(self.cookie_name())
        } else {
            ctx.header("authorization")
                .strip_prefix("Bearer ")
                .unwrap_or("")
                .into()
        };
        let key = !web && valid_device_key(&token);
        if token.len() != 43 && !key {
            if web {
                self.cookie(ctx, "");
            }
            return Err(Error::Protocol(401, "unauthorized"));
        }
        let query = if web {
            r#"WITH authenticated AS MATERIALIZED (
SELECT a.id AS account_id,d.id AS device_id,a.email,a.is_admin FROM devices d JOIN accounts a ON a.id=d.account_id WHERE d.web_hash=$1 AND NOT d.revoked AND d.expires_at>now()
), touched AS (UPDATE devices d SET last_seen=now(),expires_at=now()+interval '90 days',refresh_expires=now()+interval '90 days' FROM authenticated a WHERE d.id=a.device_id AND d.web_hash=$1 AND NOT d.revoked AND d.expires_at>now() AND (d.last_seen<now()-interval '1 minute' OR d.expires_at<now()+interval '89 days' OR d.refresh_expires<now()+interval '89 days')) SELECT account_id,device_id,email,is_admin FROM authenticated"#
        } else if key {
            r#"WITH authenticated AS MATERIALIZED (SELECT a.id AS account_id,d.id AS device_id,a.email,a.is_admin FROM devices d JOIN accounts a ON a.id=d.account_id WHERE d.api_hash=$1 AND d.web_hash IS NULL AND NOT d.revoked), touched AS (UPDATE devices d SET last_seen=now() FROM authenticated a WHERE d.id=a.device_id AND d.last_seen<now()-interval '1 minute') SELECT account_id,device_id,email,is_admin FROM authenticated"#
        } else {
            "SELECT a.id AS account_id,d.id AS device_id,a.email,a.is_admin FROM devices d JOIN accounts a ON a.id=d.account_id WHERE d.access_hash=$1 AND NOT d.revoked AND d.access_expires>now() AND d.expires_at>now()"
        };
        let row = sqlx::query(query)
            .bind(digest(&token))
            .fetch_optional(&self.db)
            .await?;
        let Some(row) = row else {
            if web {
                self.cookie(ctx, "");
            }
            return Err(Error::Protocol(401, "unauthorized"));
        };
        if web {
            self.cookie(ctx, &token);
        }
        let (account, device): (String, String) =
            (row.try_get("account_id")?, row.try_get("device_id")?);
        let email: String = row.try_get("email")?;
        ctx.principal = Some((account.clone(), device.clone(), email.clone()));
        Ok(Principal {
            account,
            device,
            email,
            admin: row.try_get("is_admin")?,
            web,
            device_key: key,
            token,
        })
    }
    pub(crate) async fn authenticate_admin(&self, ctx: &mut Context) -> Result<Principal> {
        let p = self.authenticate(ctx).await?;
        if !p.admin {
            return Err(Error::Protocol(403, "forbidden"));
        }
        Ok(p)
    }
    pub async fn lock(&self, p: &Principal, repeatable: bool) -> Result<Transaction<'_, Postgres>> {
        let mut tx = self.db.begin().await?;
        if repeatable {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await?;
        }
        let id: Option<String> =
            sqlx::query_scalar("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
                .bind(&p.account)
                .fetch_optional(&mut *tx)
                .await?;
        if id.is_none() {
            return Err(Error::Protocol(401, "unauthorized"));
        }
        let condition = if p.web {
            "web_hash=$3 AND expires_at>now()"
        } else if p.device_key {
            "api_hash=$3 AND web_hash IS NULL"
        } else {
            "access_hash=$3 AND access_expires>now() AND expires_at>now()"
        };
        let query = format!(
            "SELECT id FROM devices WHERE id=$1 AND account_id=$2 AND {condition} AND NOT revoked FOR UPDATE"
        );
        let id: Option<String> = sqlx::query_scalar(&query)
            .bind(&p.device)
            .bind(&p.account)
            .bind(digest(&p.token))
            .fetch_optional(&mut *tx)
            .await?;
        if id.is_none() {
            return Err(Error::Protocol(401, "unauthorized"));
        }
        Ok(tx)
    }
    pub fn notify(&self, account: &str, device: &str, cursor: &str) {
        self.notify_data(account, device, cursor, None);
    }
    pub fn notify_data(
        &self,
        account: &str,
        device: &str,
        cursor: &str,
        data: Option<Arc<LiveData>>,
    ) {
        self.live.send(LiveEvent {
            account: account.into(),
            device: device.into(),
            cursor: cursor.into(),
            close: false,
            data,
        });
    }
    pub fn close_live(&self, account: &str, device: &str) {
        self.live.send(LiveEvent {
            account: account.into(),
            device: device.into(),
            close: true,
            ..Default::default()
        });
    }
}
async fn handle(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request<Body>,
) -> Response {
    let (mut parts, body) = request.into_parts();
    use axum::extract::FromRequestParts;
    let upgrade = if parts.uri.path() == "/api/live/v3/events" {
        axum::extract::ws::WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .ok()
    } else {
        None
    };
    let ip = client_ip(peer.ip(), &parts.headers, &server.trusted_proxies).to_string();
    let mut ctx = Context {
        headers: parts.headers,
        path: parts.uri.path().into(),
        query: parts.uri.query().unwrap_or("").into(),
        method: parts.method.to_string(),
        ip,
        body,
        response_headers: HeaderMap::new(),
        upgrade,
        received: 0,
        principal: None,
        started: Instant::now(),
        request_id: short_request_id(),
        detail: String::new(),
        silent: false,
        cursor_rev: String::new(),
    };
    let timeout = if ctx.path == "/api/live/v3/replace-library" {
        300
    } else {
        20
    };
    let result = async {
        if !ctx.header("origin").is_empty() && ctx.header("origin") != server.origin {
            return Err(Error::Protocol(403, "origin_rejected"));
        }
        if ctx.web()
            && (ctx.header("x-live-sync-web") != "1"
                || (ctx.method != "GET"
                    && ctx.method != "HEAD"
                    && ctx.header("origin") != server.origin))
        {
            return Err(Error::Protocol(403, "origin_rejected"));
        }
        if ctx.method != "GET"
            && ctx.method != "HEAD"
            && !ctx
                .header("content-type")
                .parse::<mime::Mime>()
                .is_ok_and(|m| m.essence_str() == "application/json")
        {
            return Err(Error::Protocol(415, "json_required"));
        }
        server.dispatch(&mut ctx).await
    };
    let mut error_code: &'static str = "";
    let mut response = match tokio::time::timeout(Duration::from_secs(timeout), result).await {
        Ok(Ok(response)) => response,
        Ok(Err(Error::Protocol(status, code))) => {
            error_code = code;
            if code == "library_replaced"
                && let Some((_, device, _)) = &ctx.principal
            {
                let now = Instant::now();
                let mut replaced = server.replaced.lock().unwrap();
                replaced.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
                if replaced.insert(device.clone(), now).is_some() {
                    ctx.retry("30");
                }
            }
            json_response(status, json!({"error":code}))
        }
        Ok(Err(error)) => {
            eprintln!("request failed {} {}: {error:?}", ctx.method, ctx.path);
            error_code = "storage";
            json_response(503, json!({"error":"unavailable"}))
        }
        Err(_) => {
            error_code = "timeout";
            json_response(503, json!({"error":"unavailable"}))
        }
    };
    let headers = response.headers_mut();
    for (name, value) in &ctx.response_headers {
        headers.append(name.clone(), value.clone());
    }
    headers.insert("cache-control", "no-store".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert("referrer-policy", "no-referrer".parse().unwrap());
    headers.insert(
        "content-security-policy",
        "default-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
            .parse()
            .unwrap(),
    );
    if server.origin.starts_with("https:") {
        headers.insert(
            "strict-transport-security",
            "max-age=31536000".parse().unwrap(),
        );
    }
    if ctx.method == "HEAD" {
        *response.body_mut() = Body::empty();
    }
    let sent = axum::body::HttpBody::size_hint(response.body())
        .exact()
        .unwrap_or(0);
    let kind = crate::traffic::kind(&ctx.path);
    if let Some((account, device, _)) = &ctx.principal {
        server.traffic.add(
            account,
            device,
            chrono::Utc::now(),
            kind,
            ctx.received,
            sent,
            1,
        );
    }
    log_request(&server, &ctx, &response, kind, sent, error_code);
    response
}

pub fn parse_trusted_proxies(raw: &str) -> std::result::Result<Vec<(IpAddr, u8)>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|entry| {
            let (ip, bits) = entry.split_once('/').unwrap_or((entry, ""));
            let ip: IpAddr = ip
                .parse()
                .map_err(|_| format!("invalid TRUSTED_PROXIES entry {entry:?}"))?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            let bits = if bits.is_empty() {
                max
            } else {
                bits.parse::<u8>()
                    .ok()
                    .filter(|b| *b <= max)
                    .ok_or_else(|| format!("invalid TRUSTED_PROXIES entry {entry:?}"))?
            };
            Ok((ip, bits))
        })
        .collect()
}
fn in_network(ip: IpAddr, (net, bits): (IpAddr, u8)) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            bits == 0 || (u32::from(a) ^ u32::from(n)) >> (32 - bits) == 0
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            bits == 0 || (u128::from(a) ^ u128::from(n)) >> (128 - bits) == 0
        }
        _ => false,
    }
}
pub(crate) fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[(IpAddr, u8)]) -> IpAddr {
    if !trusted.iter().any(|net| in_network(peer, *net)) {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(|v| v.trim().trim_start_matches('[').trim_end_matches(']'))
        .and_then(|v| v.parse().ok())
        .unwrap_or(peer)
}

fn quiet_bump(map: &mut QuietMap, ctx: &Context, kind: &'static str) -> bool {
    let Some((account, device, login)) = &ctx.principal else {
        return true;
    };
    let now = Instant::now();
    match map.entry((account.clone(), device.clone(), kind)) {
        Entry::Occupied(mut entry) => {
            let entry = entry.get_mut();
            entry.count += 1;
            entry.last = now;
            entry.cursor_rev.clone_from(&ctx.cursor_rev);
            false
        }
        Entry::Vacant(entry) => {
            entry.insert(QuietEntry {
                count: 0,
                started: now,
                last: now,
                login: login.clone(),
                ip: ctx.ip.clone(),
                ua: ctx.header("user-agent").into(),
                cursor_rev: ctx.cursor_rev.clone(),
            });
            true
        }
    }
}
fn drain(
    map: &mut QuietMap,
    rid: &str,
    ends: impl Fn(&(String, String, &'static str), &QuietEntry) -> bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    map.retain(|key, entry| {
        let ends = ends(key, entry);
        if ends && entry.count > 0 {
            lines.push(format_quiet_line(rid, &key.0, &key.1, key.2, entry));
        }
        !ends
    });
    lines
}
fn drain_quiet_device(map: &mut QuietMap, account: &str, device: &str, rid: &str) -> Vec<String> {
    drain(map, rid, |(a, d, _), _| a == account && d == device)
}
fn drain_quiet(map: &mut QuietMap, now: Instant, age_s: u64) -> Vec<String> {
    drain(map, "periodic", |_, entry| {
        now.saturating_duration_since(entry.started).as_secs() >= age_s
    })
}
fn format_quiet_line(
    rid: &str,
    account: &str,
    device: &str,
    kind: &'static str,
    e: &QuietEntry,
) -> String {
    let started = e.started.elapsed().as_secs();
    let last_age = e.last.elapsed().as_secs();
    format!(
        "req quiet rid={rid} dev={device} acct={account} login={} ip={} kind={kind} count={} first_age={started} last_age={last_age} cursor_rev={} ua=\"{}\"",
        safe_token(&e.login, 256),
        e.ip,
        e.count,
        safe_token(&e.cursor_rev, 32),
        safe_token(&e.ua, 96),
    )
}
fn short_request_id() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("system random source unavailable");
    hex::encode(bytes)
}
pub(crate) fn safe_token(raw: &str, max: usize) -> String {
    let raw = raw.trim();
    let mut out = String::with_capacity(raw.len().min(max));
    for c in raw.chars() {
        if out.len() >= max {
            break;
        }
        out.push(log_char(c));
    }
    out
}
fn log_char(c: char) -> char {
    if c <= ' ' || matches!(c, '=' | '"' | '\\' | '\x7f') {
        '_'
    } else {
        c
    }
}
pub(crate) fn format_request_line(
    ctx: &Context,
    status: u16,
    kind: &'static str,
    sent: u64,
    error_code: &str,
) -> String {
    let ms = ctx.started.elapsed().as_millis();
    let (acct, dev, login) = ctx
        .principal
        .as_ref()
        .map(|(a, d, e)| (a.as_str(), d.as_str(), e.as_str()))
        .unwrap_or_default();
    let ua = safe_token(ctx.header("user-agent"), 96);
    let error = if error_code.is_empty() {
        String::new()
    } else {
        format!(" error={error_code}")
    };
    let ua_field = if ua.is_empty() {
        String::new()
    } else {
        format!(" ua=\"{ua}\"")
    };
    let user_field = if dev.is_empty() {
        String::new()
    } else {
        format!(" dev={dev} acct={acct} login={}", safe_token(login, 256))
    };
    format!(
        "req rid={} method={} path={} kind={kind} status={status}{error} ms={ms} rx={} tx={sent} ip={}{user_field}{ua_field}{}",
        ctx.request_id, ctx.method, ctx.path, ctx.received, ctx.ip, ctx.detail,
    )
}
fn log_request(
    server: &Server,
    ctx: &Context,
    response: &Response,
    kind: &'static str,
    sent: u64,
    error_code: &str,
) {
    let status = response.status().as_u16();
    let silent = ctx.silent && status < 300 && error_code.is_empty() && ctx.principal.is_some();
    if silent && !quiet_bump(&mut server.quiet.lock().unwrap(), ctx, kind) {
        return;
    }
    if !silent && let Some((acct, dev, _)) = &ctx.principal {
        let lines = drain_quiet_device(
            &mut server.quiet.lock().unwrap(),
            acct,
            dev,
            &ctx.request_id,
        );
        for line in lines {
            eprintln!("{line}");
        }
    }
    eprintln!(
        "{}",
        format_request_line(ctx, status, kind, sent, error_code)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_token_strips_whitespace_quotes_and_bounds_length() {
        assert_eq!(safe_token("mangayomi/0.9.443", 96), "mangayomi/0.9.443");
        assert_eq!(safe_token("has a space", 96), "has_a_space");
        assert_eq!(safe_token("a\"b\\c=d", 96), "a_b_c_d");
        assert_eq!(safe_token(&"x".repeat(200), 96).len(), 96);
        assert_eq!(safe_token("   spaced   ", 96), "spaced");
        assert_eq!(safe_token("", 96), "");
    }
    #[test]
    fn safe_token_handles_control_newline_quote_and_non_ascii() {
        let token = safe_token("evil\nreq rid=XX dev=X\r\tacct=Y\"\\\u{1}\u{7f}", 96);
        assert!(!token.contains('\n'));
        assert!(!token.contains('\r'));
        assert!(!token.contains('\t'));
        assert!(!token.contains('\0'));
        assert!(!token.contains('\u{1}'));
        assert!(!token.contains('\u{7f}'));
        assert!(!token.contains('"'));
        assert!(!token.contains('\\'));
        assert_eq!(
            safe_token("한국어/テスト/0.9.443", 96),
            "한국어/テスト/0.9.443"
        );
        let long = "가".repeat(200);
        let out = safe_token(&long, 10);
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
        assert!(out.len() <= 10 + 3);
        assert!(safe_token("ab\u{a0}cd", 96).contains('\u{a0}'));
    }
    #[test]
    fn log_detail_sanitizes_client_controlled_values() {
        let mut ctx = blank_ctx();
        ctx.log("reject", "duplicate_id:work.my\"evil\nfield=\u{1}\u{7f}bad");
        assert!(!ctx.detail.contains('\n'));
        assert!(!ctx.detail.contains('\0'));
        assert!(!ctx.detail.contains('\u{1}'));
        assert!(!ctx.detail.contains('\u{7f}'));
        assert!(!ctx.detail.contains('"'));
        assert_eq!(ctx.detail.matches('=').count(), 1);
        let mut ctx2 = blank_ctx();
        ctx2.log("duplicate_field_sample", "work.한글필드");
        assert_eq!(ctx2.detail, " duplicate_field_sample=work.한글필드");
    }
    #[test]
    fn drain_quiet_device_removes_all_kinds_for_that_device_only() {
        let mut map = QuietMap::new();
        let now = Instant::now();
        for (dev, kind, count) in [
            ("D1", "pull", 3u64),
            ("D1", "snapshot", 1),
            ("D2", "pull", 9),
        ] {
            map.insert(
                ("A".into(), dev.into(), kind),
                QuietEntry {
                    count,
                    started: now,
                    last: now,
                    login: "u@e.co".into(),
                    ip: "203.0.113.1".into(),
                    ua: "mangayomi/0.9.500".into(),
                    cursor_rev: "7".into(),
                },
            );
        }
        let drained = drain_quiet_device(&mut map, "A", "D1", "r123");
        assert_eq!(
            drained.len(),
            2,
            "two D1 streaks must drain, got {drained:?}"
        );
        assert!(drained.iter().all(|l| l.contains("dev=D1")));
        assert!(drained.iter().any(|l| l.contains("kind=pull count=3")));
        assert!(drained.iter().any(|l| l.contains("kind=snapshot count=1")));
        assert!(map.contains_key(&("A".into(), "D2".into(), "pull")));
        assert_eq!(map.len(), 1);
    }
    #[test]
    fn drain_quiet_evicts_aged_entries_and_emits_only_when_counted() {
        let now = Instant::now();
        let fresh = now.checked_sub(std::time::Duration::from_secs(60)).unwrap();
        let old = now
            .checked_sub(std::time::Duration::from_secs(900))
            .unwrap();
        let mut map = QuietMap::new();
        map.insert(
            ("A".into(), "FRESH".into(), "pull"),
            QuietEntry {
                count: 5,
                started: fresh,
                last: fresh,
                login: "u@e.co".into(),
                ip: "203.0.113.1".into(),
                ua: "mangayomi/0.9.500".into(),
                cursor_rev: "7".into(),
            },
        );
        map.insert(
            ("A".into(), "OLD".into(), "pull"),
            QuietEntry {
                count: 42,
                started: old,
                last: old,
                login: "u@e.co".into(),
                ip: "203.0.113.1".into(),
                ua: "mangayomi/0.9.500".into(),
                cursor_rev: "99".into(),
            },
        );
        map.insert(
            ("A".into(), "SILENT_ZERO".into(), "pull"),
            QuietEntry {
                count: 0,
                started: old,
                last: old,
                login: "u@e.co".into(),
                ip: "203.0.113.1".into(),
                ua: "mangayomi/0.9.500".into(),
                cursor_rev: "0".into(),
            },
        );
        let drained = drain_quiet(&mut map, now, 600);
        assert_eq!(drained.len(), 1);
        assert!(drained[0].contains("dev=OLD"));
        assert!(drained[0].contains("count=42"));
        assert!(drained[0].contains("cursor_rev=99"));
        assert!(map.contains_key(&("A".into(), "FRESH".into(), "pull")));
        assert!(!map.contains_key(&("A".into(), "SILENT_ZERO".into(), "pull")));
        assert!(!map.contains_key(&("A".into(), "OLD".into(), "pull")));
        let final_drained = drain_quiet(&mut map, now, 0);
        assert_eq!(final_drained.len(), 1);
        assert!(final_drained[0].contains("dev=FRESH"));
        assert!(map.is_empty());
    }
    #[test]
    fn silent_pull_after_state_change_restarts_a_fresh_streak() {
        let mut map = QuietMap::new();
        let mut ctx = blank_ctx();
        ctx.principal = Some(("A".into(), "D".into(), "u@e.co".into()));
        ctx.cursor_rev = "7".into();
        let first = quiet_bump(&mut map, &ctx, "pull");
        assert!(first, "first silent pull should be the streak starter");
        let drained = drain_quiet_device(&mut map, "A", "D", "rX");
        assert!(drained.is_empty(), "no summary line for count=0 streak");
        assert!(map.is_empty(), "count=0 placeholder must also be evicted");
        ctx.cursor_rev = "8".into();
        let second = quiet_bump(&mut map, &ctx, "pull");
        assert!(
            second,
            "the next silent pull must be a fresh streak starter, not a bump"
        );
        ctx.cursor_rev = "9".into();
        assert!(!quiet_bump(&mut map, &ctx, "pull"));
        let entry = &map[&("A".into(), "D".into(), "pull")];
        assert_eq!((entry.count, entry.cursor_rev.as_str()), (1, "9"));
    }
    fn blank_ctx() -> Context {
        Context {
            headers: HeaderMap::new(),
            path: "/x".into(),
            method: "POST".into(),
            query: String::new(),
            ip: "127.0.0.1".into(),
            body: Body::empty(),
            response_headers: HeaderMap::new(),
            upgrade: None,
            received: 0,
            principal: None,
            started: Instant::now(),
            request_id: "abcd".into(),
            detail: String::new(),
            silent: false,
            cursor_rev: String::new(),
        }
    }
    #[tokio::test]
    async fn response_gzip_is_optional_and_never_expands_body() {
        let mut ctx = blank_ctx();
        ctx.headers
            .insert("accept-encoding", "gzip".parse().unwrap());
        for raw in [b"{}".to_vec(), (33u8..127).collect(), vec![b'x'; 4096]] {
            let response = crate::sync::respond(&ctx, raw.clone()).unwrap();
            assert_eq!(response.headers()["vary"], "Accept-Encoding");
            let gzip = response.headers().contains_key("content-encoding");
            let body = to_bytes(response.into_body(), 8192).await.unwrap();
            assert!(body.len() <= raw.len());
            let decoded = if gzip {
                crate::storage::unpack(&body, 8192).unwrap()
            } else {
                body.to_vec()
            };
            assert_eq!(decoded, raw);
        }
        ctx.headers
            .insert("accept-encoding", "gzip;q=0".parse().unwrap());
        assert!(
            !crate::sync::respond(&ctx, vec![b'x'; 4096])
                .unwrap()
                .headers()
                .contains_key("content-encoding")
        );
    }
    #[test]
    fn client_ip_trusts_only_configured_proxies() {
        let trusted = parse_trusted_proxies(" 192.168.0.1, 10.0.0.0/8 ,fd00::/8").unwrap();
        let peer: IpAddr = "192.168.0.1".parse().unwrap();
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        let mut h = HeaderMap::new();
        assert_eq!(client_ip(peer, &h, &trusted), peer);
        h.insert("x-forwarded-for", "1.1.1.1, 198.51.100.7".parse().unwrap());
        assert_eq!(
            client_ip(peer, &h, &trusted),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
        h.append("x-forwarded-for", "2.2.2.2".parse().unwrap());
        assert_eq!(
            client_ip(peer, &h, &trusted),
            "2.2.2.2".parse::<IpAddr>().unwrap()
        );
        assert_eq!(client_ip(stranger, &h, &trusted), stranger);
        h.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        assert_eq!(client_ip(peer, &h, &trusted), peer);
        let v6_peer: IpAddr = "fd00::1".parse().unwrap();
        h.insert("x-forwarded-for", "2001:db8::5".parse().unwrap());
        assert_eq!(
            client_ip(v6_peer, &h, &trusted),
            "2001:db8::5".parse::<IpAddr>().unwrap()
        );
        h.insert("x-forwarded-for", "[2001:db8::6]".parse().unwrap());
        assert_eq!(
            client_ip(v6_peer, &h, &trusted),
            "2001:db8::6".parse::<IpAddr>().unwrap()
        );
        assert!(in_network("10.200.3.4".parse().unwrap(), trusted[1]));
        assert!(!in_network("11.0.0.1".parse().unwrap(), trusted[1]));
        assert!(!in_network("::ffff:10.0.0.1".parse().unwrap(), trusted[1]));
        assert!(in_network(v6_peer, ("::".parse().unwrap(), 0)));
        assert_eq!(client_ip(peer, &h, &[]), peer);
        assert!(parse_trusted_proxies("").unwrap().is_empty());
        for bad in ["1.2.3", "10.0.0.0/33", "fd00::/129", "10.0.0.0/x"] {
            assert!(parse_trusted_proxies(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn log_detail_accumulates_key_value_pairs() {
        let mut ctx = blank_ctx();
        ctx.log("seq", 42);
        ctx.log("accepted", 7);
        ctx.log("r_base_revision", 3);
        ctx.log("reject", "duplicate_id:work.my field=\"bad\"");
        assert_eq!(
            ctx.detail,
            " seq=42 accepted=7 r_base_revision=3 reject=duplicate_id:work.my_field__bad_"
        );
    }
    #[test]
    fn request_line_omits_authorization_cookie_cursor_and_password() {
        let token = "verysecrettoken_do_not_leak_12345678901234567";
        let cookie_val = "verysecretcookieval_do_not_leak_12345678901234";
        let signed_cursor = "WyJNTE5IbXJuY2xMVk5aeHRkejZqdnl1TThB.verylongsignature.do.not.leak";
        let password = "a sufficiently long password";
        let mut ctx = blank_ctx();
        ctx.method = "POST".into();
        ctx.path = "/api/live/v3/pull".into();
        ctx.headers
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        ctx.headers
            .insert("cookie", format!("live_sync={cookie_val}").parse().unwrap());
        ctx.headers
            .insert("user-agent", "mangayomi/0.9.443".parse().unwrap());
        ctx.principal = Some((
            "acct_full_id_123".into(),
            "dev_full_id_456".into(),
            "demo@example.com".into(),
        ));
        ctx.log("from", 0);
        ctx.log("next", 1);
        ctx.log("changes", 0);
        let line = format_request_line(&ctx, 200, "pull", 123, "");
        for secret in [token, cookie_val, signed_cursor, password, "Bearer "] {
            assert!(
                !line.contains(secret),
                "leaked secret {secret:?} in {line:?}"
            );
        }
        assert!(line.contains("kind=pull"));
        assert!(line.contains("login=demo@example.com"));
        assert!(line.contains(" ip=127.0.0.1 "));
        assert!(line.contains("ua=\"mangayomi/0.9.443\""));
        assert!(line.contains("from=0 next=1 changes=0"));

        let error = format_request_line(&ctx, 401, "pull", 24, "unauthorized");
        for secret in [token, cookie_val, signed_cursor, password] {
            assert!(!error.contains(secret), "leaked secret on error path");
        }
        assert!(error.contains("error=unauthorized"));
    }
    #[test]
    fn quiet_entry_summary_includes_cursor_and_ages() {
        let now = Instant::now();
        let entry = QuietEntry {
            count: 42,
            started: now - std::time::Duration::from_secs(650),
            last: now - std::time::Duration::from_secs(5),
            login: "demo@example.com".into(),
            ip: "203.0.113.1".into(),
            ua: "mangayomi/0.9.500".into(),
            cursor_rev: "12345".into(),
        };
        let line = format_quiet_line("periodic", "A", "D", "pull", &entry);
        assert!(line.starts_with(
            "req quiet rid=periodic dev=D acct=A login=demo@example.com ip=203.0.113.1 kind=pull "
        ));
        assert!(line.contains("count=42"));
        assert!(line.contains("cursor_rev=12345"));
        assert!(line.contains(" ip=203.0.113.1 "));
        assert!(line.ends_with(" ua=\"mangayomi/0.9.500\""));
        for (needle, want) in [("first_age=", 650u64), ("last_age=", 5)] {
            let n: u64 = line
                .split(needle)
                .nth(1)
                .unwrap()
                .split(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!(n.abs_diff(want) <= 1, "{needle}: got {n}, want ≈{want}");
        }
    }
}
