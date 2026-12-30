use crate::{
    e2ee::{bytes, conflict, invalid, load_vault},
    engine::{Error, Result},
    passkeys::pkce_matches,
    protocol::{digest, token},
    server::{Context, Principal, Server, json_response},
};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

pub(super) fn binding(p: &Principal, generation: i64, version: i64) -> Value {
    json!({"account":p.account,"device":p.device,"session":URL_SAFE_NO_PAD.encode(digest(&p.token)),"generation":generation,"version":version})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    code_challenge: String,
    generation: i64,
    version: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    flow: String,
    code_verifier: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    flow: String,
}

impl Server {
    pub async fn e2ee_reset_passkey(&self, ctx: &mut Context, action: &str) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        self.passkey_config()?;
        let body: Value = ctx.decode(8192, false).await?;
        if action == "reset-start" {
            let b: Start = serde_json::from_value(body).map_err(|_| invalid())?;
            bytes(&b.code_challenge, 32, 32)?;
            self.rate(ctx, &format!("e2ee-reset-start:{}", p.account), 20)
                .await?;
            self.rate(ctx, &format!("passkey-start:{}", ctx.ip), 60)
                .await?;
            let mut tx = self.lock(&p, false).await?;
            let current = load_vault(&mut tx, &p.account).await?;
            if current.is_none_or(|v| (v.generation, v.version) != (b.generation, b.version)) {
                return Err(conflict());
            }
            let has_key: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM passkeys WHERE account_id=$1)")
                    .bind(&p.account)
                    .fetch_one(&mut *tx)
                    .await?;
            if !has_key {
                return Err(Error::Protocol(400, "passkey_failed"));
            }
            sqlx::query("DELETE FROM passkey_app_flows WHERE reset_binding->>'account'=$1 AND reset_binding->>'device'=$2")
                .bind(&p.account).bind(&p.device).execute(&mut *tx).await?;
            let flow = token();
            let name: String =
                sqlx::query_scalar("SELECT name FROM devices WHERE account_id=$1 AND id=$2")
                    .bind(&p.account)
                    .bind(&p.device)
                    .fetch_one(&mut *tx)
                    .await?;
            sqlx::query("INSERT INTO passkey_app_flows(id_hash,challenge,device_name,reset_binding,expires_at) VALUES($1,$2,$3,$4,clock_timestamp()+interval '5 minutes')")
                .bind(digest(&flow)).bind(b.code_challenge).bind(name).bind(binding(&p,b.generation,b.version)).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(json_response(
                200,
                json!({"flow":flow,"authorization_url":format!("{}/passkeys/app?flow={flow}",self.origin),"expires_in":300}),
            ));
        }
        if action == "reset-cancel" {
            let b: Cancel = serde_json::from_value(body).map_err(|_| invalid())?;
            bytes(&b.flow, 32, 32)?;
            let mut tx = self.lock(&p, false).await?;
            sqlx::query("DELETE FROM passkey_app_flows WHERE id_hash=$1 AND reset_binding->>'account'=$2 AND reset_binding->>'device'=$3 AND reset_binding->>'session'=$4")
                .bind(digest(b.flow)).bind(&p.account).bind(&p.device).bind(URL_SAFE_NO_PAD.encode(digest(&p.token))).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(json_response(200, json!({})));
        }
        let b: Exchange = serde_json::from_value(body).map_err(|_| invalid())?;
        bytes(&b.flow, 32, 32)?;
        bytes(&b.code_verifier, 32, 32)?;
        let mut tx = self.lock(&p, false).await?;
        let vault = load_vault(&mut tx, &p.account)
            .await?
            .ok_or_else(conflict)?;
        let row=sqlx::query("SELECT challenge,account_id,credential_id,floor(extract(epoch FROM expires_at-clock_timestamp()))::bigint AS remaining FROM passkey_app_flows WHERE id_hash=$1 AND reset_binding=$2 AND expires_at>clock_timestamp() FOR UPDATE")
            .bind(digest(&b.flow)).bind(binding(&p,vault.generation,vault.version)).fetch_optional(&mut *tx).await?.ok_or(Error::Protocol(400,"passkey_expired"))?;
        let challenge: String = row.get("challenge");
        if !pkce_matches(&challenge, &b.code_verifier) {
            return Err(Error::Protocol(400, "passkey_expired"));
        }
        if row.get::<Option<String>, _>("account_id").as_deref() != Some(&p.account)
            || row.get::<Option<Vec<u8>>, _>("credential_id").is_none()
        {
            return Ok(json_response(200, json!({"pending":true})));
        }
        let proof = URL_SAFE_NO_PAD.encode(digest(serde_json::to_vec(&json!([
            "e2ee_reset_passkey_v1",
            b.flow,
            b.code_verifier
        ]))?));
        sqlx::query("UPDATE passkey_app_flows SET reset_proof_hash=$2 WHERE id_hash=$1")
            .bind(digest(b.flow))
            .bind(digest(&proof))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json_response(
            200,
            json!({"reset_proof":proof,"expires_in":row.get::<i64,_>("remaining")}),
        ))
    }
}
