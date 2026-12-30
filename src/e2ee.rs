use crate::{
    engine::{Error, Result},
    protocol::digest,
    server::{Context, Principal, Server, json_response},
    sync::respond,
};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Row, Transaction, postgres::PgRow};

pub(super) const MAX_COUNTER: i64 = 9_007_199_254_740_991;
pub(super) fn invalid() -> Error {
    Error::Protocol(400, "invalid_e2ee")
}
pub(super) fn conflict() -> Error {
    Error::Protocol(409, "e2ee_conflict")
}
pub(super) fn bytes(value: &str, min: usize, max: usize) -> Result<Vec<u8>> {
    let raw = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())?;
    if !(min..=max).contains(&raw.len()) || URL_SAFE_NO_PAD.encode(&raw) != value {
        return Err(invalid());
    }
    Ok(raw)
}
pub fn verify(key: &str, signature: &str, message: &[u8]) -> Result<()> {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, bytes(key, 32, 32)?)
        .verify(message, &bytes(signature, 64, 64)?)
        .map_err(|_| Error::Protocol(403, "e2ee_signature"))
}
pub fn redact_legacy(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !key.starts_with("preference.client.e2ee."));
            for field in fields.values_mut() {
                redact_legacy(field);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_legacy(item);
            }
        }
        _ => {}
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    generation: i64,
    version: i64,
    hash: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    generation: i64,
    version: i64,
    verify_key: String,
    vault: String,
    recovery: String,
    legacy: Vec<(String, String)>,
    signature: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: String,
    server: String,
    nonce: String,
    device_id: String,
    expires: i64,
    generation: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    id: String,
    generation: i64,
    #[serde(default)]
    public_key: String,
    #[serde(default)]
    r#box: String,
    #[serde(default)]
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    id: String,
    generation: i64,
    #[serde(default)]
    commitment: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    public_key: Option<String>,
    #[serde(default)]
    mac: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

const VALID_SESSION: &str = "EXISTS(SELECT 1 FROM devices d WHERE d.id=r.device_id AND d.account_id=r.account_id AND NOT d.revoked AND CASE WHEN r.device_key THEN d.api_hash=r.session_hash AND d.web_hash IS NULL ELSE d.access_hash=r.session_hash AND d.access_expires>clock_timestamp() AND d.expires_at>clock_timestamp() END) AND (r.challenge IS NULL OR EXISTS(SELECT 1 FROM devices d WHERE d.id=r.challenge->>'device_id' AND d.account_id=r.account_id AND NOT d.revoked AND CASE WHEN r.challenge_device_key THEN d.api_hash=r.challenge_session AND d.web_hash IS NULL ELSE d.access_hash=r.challenge_session AND d.access_expires>clock_timestamp() AND d.expires_at>clock_timestamp() END))";

pub(super) struct Vault {
    pub generation: i64,
    pub version: i64,
    pub verify_key: String,
    pub vault: String,
    pub recovery: String,
}
impl Vault {
    fn hash(&self) -> String {
        URL_SAFE_NO_PAD.encode(digest(format!(
            "{}.{}.{}",
            self.verify_key, self.vault, self.recovery
        )))
    }
    fn is_known(&self, body: &Value) -> Result<bool> {
        let body = body.as_object().ok_or_else(invalid)?;
        if body.is_empty() {
            return Ok(false);
        }
        let known = body
            .get("known")
            .filter(|known| known.is_object() && body.len() == 1)
            .ok_or_else(invalid)?;
        let known: Known = serde_json::from_value(known.clone()).map_err(|_| invalid())?;
        bytes(&known.hash, 32, 32)?;
        let counters = 1..=MAX_COUNTER;
        if !counters.contains(&known.generation) || !counters.contains(&known.version) {
            return Err(invalid());
        }
        Ok(known.generation == self.generation
            && known.version == self.version
            && known.hash == self.hash())
    }
}
pub(super) async fn load_vault(db: &mut PgConnection, account: &str) -> Result<Option<Vault>> {
    let row = sqlx::query("SELECT generation,version,verify_key,vault,recovery FROM e2ee_fresh_vaults WHERE account_id=$1")
        .bind(account)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| Vault {
        generation: r.get("generation"),
        version: r.get("version"),
        verify_key: r.get("verify_key"),
        vault: r.get("vault"),
        recovery: r.get("recovery"),
    }))
}
pub(super) async fn unix_now(db: &mut PgConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
            .fetch_one(db)
            .await?,
    )
}
async fn pending_request(
    db: &mut PgConnection,
    p: &Principal,
    vault: &Vault,
    id: &str,
    now: i64,
) -> Result<PgRow> {
    let query = format!(
        "SELECT * FROM e2ee_fresh_requests r WHERE account_id=$1 AND id=$2 AND generation=$3 AND expires>$4 AND NOT consumed AND sas_start IS NOT NULL AND {VALID_SESSION}"
    );
    sqlx::query(&query)
        .bind(&p.account)
        .bind(id)
        .bind(vault.generation)
        .bind(now)
        .fetch_optional(db)
        .await?
        .ok_or_else(conflict)
}

fn not_owner() -> Error {
    Error::Protocol(403, "e2ee_request_owner")
}
fn requested_by(row: &PgRow, p: &Principal) -> bool {
    row.get::<String, _>("device_id") == p.device
        && row.get::<Vec<u8>, _>("session_hash") == digest(&p.token)
}
fn sas_owner(row: &PgRow, p: &Principal) -> Result<()> {
    if row
        .get::<Option<Value>, _>("challenge")
        .as_ref()
        .and_then(|v| v["device_id"].as_str())
        != Some(&p.device)
        || row
            .get::<Option<Vec<u8>>, _>("challenge_session")
            .as_deref()
            != Some(digest(&p.token).as_slice())
    {
        return Err(not_owner());
    }
    Ok(())
}

fn stage_bytes(value: &Option<String>, len: usize) -> Result<&str> {
    let value = value.as_deref().ok_or_else(invalid)?;
    bytes(value, len, len)?;
    Ok(value)
}

impl Server {
    pub async fn e2ee(&self, ctx: &mut Context, action: &str) -> Result<Response> {
        if action == "reset" {
            return self.e2ee_reset(ctx).await;
        }
        if matches!(action, "reset-start" | "reset-exchange" | "reset-cancel") {
            return self.e2ee_reset_passkey(ctx, action).await;
        }
        let p = self.authenticate(ctx).await?;
        let body: Value = ctx.decode(128 << 10, false).await?;
        let mut tx = self.lock(&p, false).await?;
        let vault = load_vault(&mut tx, &p.account).await?.unwrap_or(Vault {
            generation: 0,
            version: 0,
            verify_key: String::new(),
            vault: String::new(),
            recovery: String::new(),
        });
        let now = unix_now(&mut tx).await?;
        match action {
            "state" => {
                let known = vault.is_known(&body)?;
                let result = state(&mut tx, &p, &vault, now, known).await?;
                tx.commit().await?;
                return respond(ctx, serde_json::to_vec(&result)?);
            }
            "commit" => commit(&mut tx, &p, &vault, body).await?,
            "request" => request(&mut tx, &p, &vault, now, body).await?,
            "challenge" | "reveal" | "answer" | "confirm" => {
                stage(&mut tx, &p, &vault, now, action, body).await?
            }
            "approve" | "reject" | "cancel" => {
                decide(&mut tx, &p, &vault, now, action, body).await?
            }
            _ => return Err(invalid()),
        }
        tx.commit().await?;
        Ok(json_response(200, json!({})))
    }
}
type Tx<'a> = Transaction<'a, Postgres>;
async fn state(
    tx: &mut Tx<'_>,
    p: &Principal,
    vault: &Vault,
    now: i64,
    known: bool,
) -> Result<Value> {
    let query = format!(
        "SELECT * FROM e2ee_fresh_requests r WHERE account_id=$1 AND generation=$2 AND expires>$3 AND sas_start IS NOT NULL AND {VALID_SESSION} ORDER BY id"
    );
    let rows = sqlx::query(&query)
        .bind(&p.account)
        .bind(vault.generation)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
    let mut requests = Vec::new();
    let mut approvals = Vec::new();
    for row in rows {
        if !row.get::<bool, _>("consumed") {
            let start: Value = row.get("sas_start");
            requests.push(json!({"id":row.get::<String,_>("id"),"generation":vault.generation,"device_id":row.get::<String,_>("device_id"),"expires":row.get::<i64,_>("expires"),"server":start[1],"nonce":start[7],"challenge":row.get::<Option<Value>,_>("challenge"),"reveal":row.get::<Option<Value>,_>("reveal"),"answer":row.get::<Option<Value>,_>("answer"),"confirm":row.get::<Option<Value>,_>("confirm")}));
        } else if requested_by(&row, p)
            && let Some(approval) = row.get::<Option<Value>, _>("approval")
        {
            approvals.push(approval);
        }
    }
    if known {
        return Ok(
            json!({"domain":"e2ee_fresh_v1","generation":vault.generation,"version":vault.version,"unchanged":true,"requests":requests,"approvals":approvals}),
        );
    }
    Ok(
        json!({"domain":"e2ee_fresh_v1","generation":vault.generation,"version":vault.version,"verify_key":vault.verify_key,"vault":vault.vault,"recovery":vault.recovery,"requests":requests,"approvals":approvals}),
    )
}
async fn commit(tx: &mut Tx<'_>, p: &Principal, vault: &Vault, body: Value) -> Result<()> {
    let b: Commit = serde_json::from_value(body).map_err(|_| invalid())?;
    bytes(&b.verify_key, 32, 32)?;
    bytes(&b.vault, 28, 65536)?;
    bytes(&b.recovery, 60, 60)?;
    if b.version != vault.version + 1
        || b.version > MAX_COUNTER
        || b.generation < 1
        || b.generation > MAX_COUNTER
        || (b.generation != vault.generation && b.generation != vault.generation + 1)
    {
        return Err(conflict());
    }
    if !b.legacy.is_empty() {
        return Err(invalid());
    }
    if vault.generation != 0 {
        let same_key = b.verify_key == vault.verify_key;
        let same_recovery = b.recovery == vault.recovery;
        let reused = same_key || same_recovery || b.vault == vault.vault;
        if b.generation == vault.generation && !(same_key && same_recovery)
            || b.generation != vault.generation && reused
        {
            return Err(conflict());
        }
    }
    let message = json!([
        "e2ee_fresh_v1",
        p.account,
        p.device,
        "commit",
        b.generation,
        b.version,
        b.verify_key,
        b.vault,
        b.recovery,
        b.legacy
    ]);
    verify(
        if vault.generation != 0 {
            &vault.verify_key
        } else {
            &b.verify_key
        },
        &b.signature,
        &serde_json::to_vec(&message)?,
    )?;
    sqlx::query("INSERT INTO e2ee_fresh_vaults(account_id,generation,version,verify_key,vault,recovery) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(account_id) DO UPDATE SET generation=excluded.generation,version=excluded.version,verify_key=excluded.verify_key,vault=excluded.vault,recovery=excluded.recovery")
        .bind(&p.account).bind(b.generation).bind(b.version).bind(b.verify_key).bind(b.vault).bind(b.recovery).execute(&mut **tx).await?;
    if b.generation != vault.generation {
        sqlx::query(
            "UPDATE e2ee_fresh_requests SET consumed=true,approval=NULL WHERE account_id=$1",
        )
        .bind(&p.account)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
async fn request(
    tx: &mut Tx<'_>,
    p: &Principal,
    vault: &Vault,
    now: i64,
    body: Value,
) -> Result<()> {
    let b: Request = serde_json::from_value(body).map_err(|_| invalid())?;
    bytes(&b.id, 32, 32)?;
    bytes(&b.nonce, 32, 32)?;
    if b.server.is_empty() || b.server.len() > 2048 || b.server.chars().any(char::is_control) {
        return Err(invalid());
    }
    let start = json!([
        "e2ee_fresh_v1",
        b.server,
        p.account,
        "request",
        vault.generation,
        vault.verify_key,
        b.device_id,
        b.nonce,
        b.expires
    ]);
    if URL_SAFE_NO_PAD.encode(digest(serde_json::to_vec(&start)?)) != b.id {
        return Err(invalid());
    }
    if b.device_id != p.device {
        return Err(invalid());
    }
    if vault.generation == 0
        || b.generation != vault.generation
        || b.expires <= now
        || b.expires > now + 300
    {
        return Err(conflict());
    }
    if let Some(row) = sqlx::query("SELECT sas_start,device_id,session_hash,consumed,expires FROM e2ee_fresh_requests WHERE account_id=$1 AND id=$2")
        .bind(&p.account).bind(&b.id).fetch_optional(&mut **tx).await? {
        if row.get::<Option<Value>,_>("sas_start").as_ref() != Some(&start)
            || !requested_by(&row, p)
            || row.get::<bool,_>("consumed")
            || row.get::<i64,_>("expires") <= now { return Err(conflict()); }
        return Ok(());
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM e2ee_fresh_requests WHERE account_id=$1 AND expires>$2 AND generation=$3").bind(&p.account).bind(now).bind(vault.generation).fetch_one(&mut **tx).await?;
    if count >= 100 {
        return Err(Error::Protocol(429, "e2ee_busy"));
    }
    let result = sqlx::query("INSERT INTO e2ee_fresh_requests(account_id,id,generation,device_id,session_hash,device_key,expires,public_key,sas_start) VALUES($1,$2,$3,$4,$5,$6,$7,'',$8) ON CONFLICT DO NOTHING")
        .bind(&p.account).bind(b.id).bind(vault.generation).bind(&p.device).bind(digest(&p.token)).bind(p.device_key).bind(b.expires).bind(start).execute(&mut **tx).await?;
    if result.rows_affected() != 1 {
        return Err(conflict());
    }
    Ok(())
}
async fn stage(
    tx: &mut Tx<'_>,
    p: &Principal,
    vault: &Vault,
    now: i64,
    action: &str,
    body: Value,
) -> Result<()> {
    let b: Stage = serde_json::from_value(body.clone()).map_err(|_| invalid())?;
    bytes(&b.id, 32, 32)?;
    if vault.generation == 0 || b.generation != vault.generation {
        return Err(conflict());
    }
    let expected: &[&str] = match action {
        "challenge" => &["id", "generation", "commitment", "nonce", "signature"],
        "reveal" => &["id", "generation", "public_key"],
        "answer" => &["id", "generation", "public_key", "mac"],
        _ => &["id", "generation", "mac"],
    };
    if body
        .as_object()
        .is_none_or(|o| o.len() != expected.len() || expected.iter().any(|k| !o.contains_key(*k)))
    {
        return Err(invalid());
    }
    let row = pending_request(tx, p, vault, &b.id, now).await?;
    if action == "reveal" || action == "confirm" {
        if !requested_by(&row, p) {
            return Err(not_owner());
        }
    } else if action == "challenge" {
        if row.get::<String, _>("device_id") == p.device {
            return Err(conflict());
        }
        let commitment = stage_bytes(&b.commitment, 32)?;
        let nonce = stage_bytes(&b.nonce, 32)?;
        let signature = stage_bytes(&b.signature, 64)?;
        verify(
            &vault.verify_key,
            signature,
            &serde_json::to_vec(&json!([
                "e2ee_fresh_v1",
                p.account,
                p.device,
                "challenge",
                vault.generation,
                b.id,
                commitment,
                nonce
            ]))?,
        )?;
        if row.get::<Option<Value>, _>("challenge").is_some() {
            sas_owner(&row, p)?;
        }
    } else {
        sas_owner(&row, p)?;
    }
    let previous = match action {
        "reveal" => "challenge",
        "answer" => "reveal",
        "confirm" => "answer",
        _ => "sas_start",
    };
    if row.get::<Option<Value>, _>(previous).is_none() {
        return Err(conflict());
    }
    if action == "reveal" || action == "answer" {
        stage_bytes(&b.public_key, 32)?;
    }
    if action == "answer" || action == "confirm" {
        stage_bytes(&b.mac, 32)?;
    }
    if action == "answer" {
        let start: Value = row.get("sas_start");
        let challenge: Value = row.get("challenge");
        let commitment = URL_SAFE_NO_PAD.encode(digest(
            [
                b.public_key.as_ref().unwrap().as_bytes(),
                &serde_json::to_vec(&start)?,
            ]
            .concat(),
        ));
        if challenge["commitment"] != commitment {
            return Err(conflict());
        }
    }
    let mut stage = body;
    stage["device_id"] = json!(p.device);
    if let Some(saved) = row.get::<Option<Value>, _>(action) {
        if saved != stage {
            return Err(conflict());
        }
    } else if action == "challenge" {
        sqlx::query("UPDATE e2ee_fresh_requests SET challenge=$3,challenge_session=$4,challenge_device_key=$5 WHERE account_id=$1 AND id=$2").bind(&p.account).bind(&b.id).bind(stage).bind(digest(&p.token)).bind(p.device_key).execute(&mut **tx).await?;
    } else {
        let query =
            format!("UPDATE e2ee_fresh_requests SET {action}=$3 WHERE account_id=$1 AND id=$2");
        sqlx::query(&query)
            .bind(&p.account)
            .bind(&b.id)
            .bind(stage)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
async fn decide(
    tx: &mut Tx<'_>,
    p: &Principal,
    vault: &Vault,
    now: i64,
    action: &str,
    body: Value,
) -> Result<()> {
    let b: Decision = serde_json::from_value(body).map_err(|_| invalid())?;
    bytes(&b.id, 32, 32)?;
    if vault.generation == 0 || b.generation != vault.generation {
        return Err(conflict());
    }
    let row = pending_request(tx, p, vault, &b.id, now).await?;
    let approval = if action == "cancel" {
        if !b.signature.is_empty() || !b.public_key.is_empty() || !b.r#box.is_empty() {
            return Err(invalid());
        }
        if !requested_by(&row, p) {
            return Err(not_owner());
        }
        None
    } else {
        let message = if action == "approve" {
            if row.get::<Option<Value>, _>("confirm").is_none() {
                return Err(conflict());
            }
            sas_owner(&row, p)?;
            bytes(&b.public_key, 32, 32)?;
            bytes(&b.r#box, 48, 48)?;
            json!([
                "e2ee_fresh_v1",
                p.account,
                p.device,
                "approve",
                vault.generation,
                b.id,
                b.public_key,
                b.r#box
            ])
        } else {
            if !b.public_key.is_empty() || !b.r#box.is_empty() {
                return Err(invalid());
            }
            json!([
                "e2ee_fresh_v1",
                p.account,
                p.device,
                "reject",
                vault.generation,
                b.id
            ])
        };
        verify(
            &vault.verify_key,
            &b.signature,
            &serde_json::to_vec(&message)?,
        )?;
        (action == "approve").then(|| json!({"id":b.id,"generation":vault.generation,"public_key":b.public_key,"box":b.r#box,"signature":b.signature,"device_id":p.device}))
    };
    sqlx::query(
        "UPDATE e2ee_fresh_requests SET consumed=true,approval=$3 WHERE account_id=$1 AND id=$2",
    )
    .bind(&p.account)
    .bind(b.id)
    .bind(approval)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vault_hash_matches_values_from_another_tool() {
        let enc = |n: u8, len: usize| URL_SAFE_NO_PAD.encode(vec![n; len]);
        let mut vault = Vault {
            generation: 1,
            version: 3,
            verify_key: enc(1, 32),
            vault: enc(2, 40),
            recovery: enc(3, 60),
        };
        assert_eq!(vault.hash(), "SDmxEytN_i8rvXiuBDHpwUvB7C24yjf2JH2HsWlsxpk");
        vault.recovery.clear();
        assert_eq!(vault.hash(), "vCIxewqfPCyy9fc3NPNyK6I4aEvpdVgN87D2SqeJpn8");
    }
}
