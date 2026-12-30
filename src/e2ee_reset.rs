use crate::{
    crypto::check_password_blocking,
    e2ee::{MAX_COUNTER, bytes, conflict, invalid, load_vault, unix_now, verify},
    engine::{Error, Result},
    protocol::digest,
    server::{Context, Server, json_response},
};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reset {
    generation: i64,
    version: i64,
    verify_key: String,
    vault: String,
    recovery: String,
    signature: String,
    password: Option<String>,
    reset_proof: Option<String>,
    expires: i64,
}

impl Server {
    pub async fn e2ee_reset(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let body: serde_json::Value = ctx.decode(128 << 10, false).await?;
        let b: Reset = serde_json::from_value(body).map_err(|_| invalid())?;
        bytes(&b.verify_key, 32, 32)?;
        bytes(&b.vault, 28, 65536)?;
        bytes(&b.recovery, 60, 60)?;
        let _permit = match (&b.password, &b.reset_proof) {
            (Some(password), None) if !password.is_empty() && password.len() <= 1024 => {
                Some(self.credential_gate(ctx, &p.email).await?)
            }
            (None, Some(proof)) => {
                bytes(proof, 32, 32)?;
                None
            }
            _ => return Err(Error::Protocol(401, "invalid_credentials")),
        };
        let mut tx = self.lock(&p, false).await?;
        let current = load_vault(&mut tx, &p.account)
            .await?
            .ok_or_else(conflict)?;
        let (generation, version) = (current.generation, current.version);
        if b.generation != generation + 1
            || b.version != version + 1
            || b.generation > MAX_COUNTER
            || b.version > MAX_COUNTER
            || b.verify_key == current.verify_key
            || b.vault == current.vault
            || b.recovery == current.recovery
        {
            return Err(conflict());
        }
        let mut message = json!([
            "e2ee_fresh_v1",
            p.account,
            p.device,
            if b.reset_proof.is_some() {
                "reset-passkey"
            } else {
                "reset"
            },
            b.generation,
            b.version,
            b.verify_key,
            b.vault,
            b.recovery,
            URL_SAFE_NO_PAD.encode(digest(&p.token)),
            b.expires
        ]);
        if let Some(proof) = &b.reset_proof {
            message
                .as_array_mut()
                .unwrap()
                .push(json!(URL_SAFE_NO_PAD.encode(digest(proof))));
        }
        verify(&b.verify_key, &b.signature, &serde_json::to_vec(&message)?)?;
        if let Some(password) = b.password {
            let encoded: String =
                sqlx::query_scalar("SELECT password_hash FROM accounts WHERE id=$1")
                    .bind(&p.account)
                    .fetch_one(&mut *tx)
                    .await?;
            if !check_password_blocking(password, encoded).await? {
                return Err(Error::Protocol(401, "invalid_credentials"));
            }
        } else if let Some(proof) = b.reset_proof {
            let used=sqlx::query("DELETE FROM passkey_app_flows WHERE reset_proof_hash=$1 AND reset_binding=$2 AND account_id=$3 AND credential_id IS NOT NULL AND expires_at>clock_timestamp()")
                .bind(digest(proof)).bind(crate::e2ee_reset_passkey::binding(&p,generation,version)).bind(&p.account).execute(&mut *tx).await?;
            if used.rows_affected() != 1 {
                return Err(Error::Protocol(400, "passkey_expired"));
            }
        }
        let now = unix_now(&mut tx).await?;
        if b.expires <= now || b.expires > now + 300 {
            return Err(invalid());
        }
        let changed = sqlx::query("UPDATE e2ee_fresh_vaults SET generation=$2,version=$3,verify_key=$4,vault=$5,recovery=$6 WHERE account_id=$1 AND generation=$7 AND version=$8")
            .bind(&p.account).bind(b.generation).bind(b.version).bind(b.verify_key)
            .bind(b.vault).bind(b.recovery).bind(generation).bind(version)
            .execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(conflict());
        }
        sqlx::query(
            "UPDATE e2ee_fresh_requests SET consumed=true,approval=NULL WHERE account_id=$1",
        )
        .bind(&p.account)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM passkey_app_flows WHERE reset_binding->>'account'=$1")
            .bind(&p.account)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json_response(200, json!({})))
    }
}
