use crate::{
    engine::{Error, Result},
    protocol::{digest, token},
    server::{Context, Principal, Server, json_response},
};
use axum::{body::Body, response::Response};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::{net::IpAddr, time::Duration};
use subtle::ConstantTimeEq;
use webauthn_rs_core::{WebauthnCore, proto::*};
fn failed() -> Error {
    Error::Protocol(400, "passkey_failed")
}
fn passkey_token(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
pub(crate) fn pkce_matches(challenge: &str, verifier: &str) -> bool {
    challenge
        .as_bytes()
        .ct_eq(URL_SAFE_NO_PAD.encode(digest(verifier)).as_bytes())
        .into()
}
fn decode_url(v: &Value) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(v.as_str().ok_or_else(failed)?)
        .map_err(|_| failed())
}
fn go_credential(v: &Value) -> Result<Credential> {
    let bytes = STANDARD
        .decode(v["publicKey"].as_str().ok_or_else(failed)?)
        .map_err(|_| failed())?;
    let cbor: serde_cbor_2::Value = serde_cbor_2::from_slice(&bytes).map_err(|_| failed())?;
    let key = COSEKey::try_from(&cbor).map_err(|_| failed())?;
    let id = STANDARD
        .decode(v["id"].as_str().ok_or_else(failed)?)
        .map_err(|_| failed())?;
    Ok(Credential {
        cred_id: id.into(),
        cred: key,
        counter: v["authenticator"]["signCount"]
            .as_u64()
            .unwrap_or(0)
            .try_into()
            .map_err(|_| failed())?,
        transports: serde_json::from_value(v.get("transport").cloned().unwrap_or(Value::Null))?,
        user_verified: v["flags"]["userVerified"].as_bool().unwrap_or(false),
        backup_eligible: v["flags"]["backupEligible"].as_bool().unwrap_or(false),
        backup_state: v["flags"]["backupState"].as_bool().unwrap_or(false),
        registration_policy: UserVerificationPolicy::Required,
        extensions: Default::default(),
        attestation: Default::default(),
        attestation_format: AttestationFormat::None,
    })
}
fn store_credential(c: &Credential, input: &Value) -> Result<Value> {
    let bytes = decode_url(&input["response"]["attestationObject"])?;
    let value: serde_cbor_2::Value = serde_cbor_2::from_slice(&bytes).map_err(|_| failed())?;
    let serde_cbor_2::Value::Map(map) = value else {
        return Err(failed());
    };
    let Some(serde_cbor_2::Value::Bytes(auth)) =
        map.get(&serde_cbor_2::Value::Text("authData".into()))
    else {
        return Err(failed());
    };
    if auth.len() < 55 {
        return Err(failed());
    }
    let len = u16::from_be_bytes([auth[53], auth[54]]) as usize;
    if auth.len() < 55 + len {
        return Err(failed());
    }
    let mut reader = &auth[55 + len..];
    let key: serde_cbor_2::Value = serde_cbor_2::from_reader(&mut reader).map_err(|_| failed())?;
    let public_key = serde_cbor_2::to_vec(&key).map_err(|_| failed())?;
    Ok(
        json!({"id":STANDARD.encode(c.cred_id.as_ref()),"publicKey":STANDARD.encode(public_key),"attestationType":"none","attestationFormat":input["response"].get("attestationFormat").cloned().unwrap_or(json!("none")),"transport":c.transports,"flags":{"userPresent":true,"userVerified":c.user_verified,"backupEligible":c.backup_eligible,"backupState":c.backup_state},"authenticator":{"AAGUID":STANDARD.encode(&auth[37..53]),"signCount":c.counter,"cloneWarning":false,"attachment":input.get("authenticatorAttachment").cloned().unwrap_or(json!(""))},"attestation":{}}),
    )
}
impl Server {
    pub fn passkey_config(&self) -> Result<WebauthnCore> {
        let url = url::Url::parse(&self.origin)
            .map_err(|_| Error::Protocol(503, "passkey_unavailable"))?;
        let host = url
            .host_str()
            .ok_or(Error::Protocol(503, "passkey_unavailable"))?
            .trim_matches(['[', ']'])
            .to_owned();
        if url.scheme() != "https"
            && !(url.scheme() == "http"
                && (host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())))
        {
            return Err(Error::Protocol(503, "passkey_unavailable"));
        }
        Ok(WebauthnCore::new_unsafe_experts_only(
            "Glitch Live Sync",
            &host,
            vec![url],
            Duration::from_secs(300),
            Some(false),
            Some(false),
        ))
    }
    fn rp(&self) -> String {
        url::Url::parse(&self.origin)
            .unwrap()
            .host_str()
            .unwrap()
            .trim_matches(['[', ']'])
            .into()
    }
    fn browser_name(&self) -> &str {
        if self.origin.starts_with("https:") {
            "__Host-live_passkey"
        } else {
            "live_passkey"
        }
    }
    fn browser(&self, ctx: &Context) -> String {
        let token = ctx.cookie(self.browser_name());
        if passkey_token(&token) {
            token
        } else {
            String::new()
        }
    }
    fn browser_start(&self, ctx: &mut Context) -> String {
        let mut browser = self.browser(ctx);
        if browser.is_empty() {
            browser = token();
        }
        self.set_cookie(ctx, self.browser_name(), &browser, 600);
        browser
    }
    async fn credentials(
        &self,
        db: &mut PgConnection,
        account: &str,
    ) -> Result<Vec<(Value, Credential)>> {
        let rows = sqlx::query(
            "SELECT credential FROM passkeys WHERE account_id=$1 AND rp_id=$2 ORDER BY created_at",
        )
        .bind(account)
        .bind(self.rp())
        .fetch_all(db)
        .await?;
        rows.into_iter()
            .map(|r| {
                let v: Value = r.try_get("credential")?;
                let c = go_credential(&v)?;
                Ok((v, c))
            })
            .collect()
    }
    pub async fn passkey_begin(&self, ctx: &mut Context) -> Result<Response> {
        let wa = self.passkey_config()?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            name: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            flow: String,
        }
        let mut b: Input = ctx.decode(8192, false).await?;
        self.rate(ctx, &format!("passkey-begin:{}", ctx.ip), 100)
            .await?;
        let register = ctx.path.contains("/register/");
        let kind = if register { "register" } else { "login" };
        let mut account = None;
        let mut device = None;
        let mut flow_hash = None;
        let (options, state) = if register {
            let p = self.authenticate(ctx).await?;
            let mut tx = self.lock(&p, false).await?;
            let credentials = self.credentials(&mut tx, &p.account).await?;
            if credentials.len() >= 20 {
                return Err(Error::Protocol(409, "passkey_limit"));
            }
            tx.commit().await?;
            b.name = b.name.trim().into();
            if b.name.is_empty() {
                b.name = "패스키".into();
            }
            if b.name.len() > 100 || !b.flow.is_empty() {
                return Err(Error::Protocol(400, "invalid_request"));
            }
            let builder = wa
                .new_challenge_register_builder(p.account.as_bytes(), &p.email, &p.email)
                .map_err(|_| Error::Protocol(503, "passkey_unavailable"))?
                .user_verification_policy(UserVerificationPolicy::Required)
                .require_resident_key(true)
                .exclude_credentials(Some(
                    credentials.into_iter().map(|(_, c)| c.cred_id).collect(),
                ));
            let (options, state) = wa
                .generate_challenge_register(builder)
                .map_err(|_| Error::Protocol(503, "passkey_unavailable"))?;
            account = Some(p.account);
            device = Some(p.device);
            (serde_json::to_value(options)?, serde_json::to_value(state)?)
        } else {
            if !b.flow.is_empty() {
                if !passkey_token(&b.flow) {
                    return Err(Error::Protocol(400, "passkey_expired"));
                }
                let id:Option<Vec<u8>>=sqlx::query_scalar("SELECT id_hash FROM passkey_app_flows WHERE id_hash=$1 AND browser_hash=$2 AND account_id IS NULL AND expires_at>now()").bind(digest(&b.flow)).bind(digest(self.browser(ctx))).fetch_optional(&self.db).await?;
                flow_hash = Some(id.ok_or(Error::Protocol(400, "passkey_expired"))?);
            }
            let builder = wa
                .new_challenge_authenticate_builder(vec![], Some(UserVerificationPolicy::Required))
                .map_err(|_| Error::Protocol(503, "passkey_unavailable"))?;
            let (options, state) = wa
                .generate_challenge_authenticate(builder)
                .map_err(|_| Error::Protocol(503, "passkey_unavailable"))?;
            (serde_json::to_value(options)?, serde_json::to_value(state)?)
        };
        let mut saved = json!({"challenge":options["publicKey"]["challenge"],"rpId":self.rp(),"expires":Utc::now()+chrono::Duration::minutes(5),"userVerification":"required","_rust":state});
        if let Some(account) = &account {
            saved["user_id"] = json!(STANDARD.encode(account));
            saved["credParams"] = options["publicKey"]["pubKeyCredParams"].clone();
        }
        let id = token();
        let browser = self.browser_start(ctx);
        sqlx::query("INSERT INTO passkey_ceremonies(id_hash,browser_hash,kind,account_id,device_id,flow_hash,name,session_data) VALUES($1,$2,$3,$4,$5,$6,$7,$8)").bind(digest(&id)).bind(digest(browser)).bind(kind).bind(account).bind(device).bind(flow_hash).bind(b.name).bind(saved).execute(&self.db).await?;
        Ok(json_response(200, json!({"ceremony":id,"options":options})))
    }
    pub async fn passkey_finish(&self, ctx: &mut Context) -> Result<Response> {
        let wa = self.passkey_config()?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            ceremony: String,
            credential: Value,
        }
        let b: Input = ctx.decode(65536, false).await?;
        let browser = self.browser(ctx);
        if !passkey_token(&b.ceremony) || browser.is_empty() {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let register = ctx.path.contains("/register/");
        let principal = if register {
            Some(self.authenticate(ctx).await?)
        } else {
            None
        };
        let row=sqlx::query("DELETE FROM passkey_ceremonies WHERE id_hash=$1 AND browser_hash=$2 AND kind=$3 AND expires_at>now() RETURNING session_data,COALESCE(account_id,'') AS account,COALESCE(device_id,'') AS device,name,flow_hash").bind(digest(&b.ceremony)).bind(digest(&browser)).bind(if register {"register"} else {"login"}).fetch_optional(&self.db).await?.ok_or(Error::Protocol(400,"passkey_expired"))?;
        let saved: Value = row.try_get("session_data")?;
        let client: Value =
            serde_json::from_slice(&decode_url(&b.credential["response"]["clientDataJSON"])?)
                .map_err(|_| failed())?;
        if client
            .get("crossOrigin")
            .is_some_and(|v| !v.is_null() && v != false)
        {
            return Err(failed());
        }

        let account: String = row.try_get("account")?;
        let device: String = row.try_get("device")?;
        let flow_hash: Option<Vec<u8>> = row.try_get("flow_hash")?;
        if saved
            .get("rpId")
            .and_then(Value::as_str)
            .is_some_and(|rp| !rp.is_empty() && rp != self.rp())
            || saved
                .get("origin")
                .and_then(Value::as_str)
                .is_some_and(|o| !o.is_empty() && o != self.origin)
        {
            return Err(failed());
        }
        if let Some(expires) = saved.get("expires").and_then(Value::as_str)
            && DateTime::parse_from_rfc3339(expires).map_err(|_| failed())? < Utc::now()
        {
            return Err(failed());
        }
        if let Some(p) = principal {
            if p.account != account || p.device != device {
                return Err(Error::Protocol(401, "unauthorized"));
            }
            let mut tx = self.lock(&p, false).await?;
            let credentials = self.credentials(&mut tx, &p.account).await?;
            if credentials.len() >= 20 {
                return Err(Error::Protocol(409, "passkey_limit"));
            }
            let mut state = if let Some(state) = saved.get("_rust") {
                state.clone()
            } else {
                let builder = wa
                    .new_challenge_register_builder(p.account.as_bytes(), &p.email, &p.email)
                    .map_err(|_| failed())?
                    .user_verification_policy(UserVerificationPolicy::Required)
                    .require_resident_key(true);
                let (_, state) = wa
                    .generate_challenge_register(builder)
                    .map_err(|_| failed())?;
                serde_json::to_value(state)?
            };
            state["challenge"] = saved["challenge"].clone();
            let state: RegistrationState = serde_json::from_value(state)?;
            let response: RegisterPublicKeyCredential =
                serde_json::from_value(b.credential.clone()).map_err(|_| failed())?;
            let credential = wa
                .register_credential(&response, &state, None)
                .map_err(|_| failed())?;
            let encoded = store_credential(&credential, &b.credential)?;
            let tag=sqlx::query("INSERT INTO passkeys(credential_id,account_id,rp_id,name,credential) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING").bind(credential.cred_id.as_ref()).bind(&p.account).bind(self.rp()).bind(row.try_get::<String,_>("name")?).bind(encoded).execute(&mut *tx).await?;
            if tag.rows_affected() != 1 {
                return Err(Error::Protocol(409, "passkey_exists"));
            }
            sqlx::query("UPDATE devices SET passkey_authenticated_at=now() WHERE id=$1")
                .bind(&p.device)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(json_response(200, json!({"ok":true})));
        }
        let handle = decode_url(&b.credential["response"]["userHandle"])?;
        let handle = String::from_utf8(handle).map_err(|_| failed())?;
        if !passkey_token(&handle) {
            return Err(failed());
        }
        let id = decode_url(&b.credential["rawId"])?;
        let mut tx = self.db.begin().await?;
        let row=sqlx::query("SELECT a.id,a.email,a.is_admin FROM accounts a JOIN passkeys k ON k.account_id=a.id WHERE a.id=$1 AND k.credential_id=$2 AND k.rp_id=$3 FOR UPDATE OF a").bind(&handle).bind(&id).bind(self.rp()).fetch_optional(&mut *tx).await?.ok_or_else(failed)?;
        let p = Principal {
            account: row.try_get("id")?,
            email: row.try_get("email")?,
            admin: row.try_get("is_admin")?,
            device: String::new(),
            token: String::new(),
            web: true,
            device_key: false,
        };
        let credentials = self.credentials(&mut tx, &p.account).await?;
        let (mut stored, original) = credentials
            .iter()
            .find(|(_, c)| c.cred_id.as_ref() == id)
            .cloned()
            .ok_or_else(failed)?;
        let mut state = if let Some(state) = saved.get("_rust") {
            state.clone()
        } else {
            let builder = wa
                .new_challenge_authenticate_builder(vec![], Some(UserVerificationPolicy::Required))
                .map_err(|_| failed())?;
            let (_, state) = wa
                .generate_challenge_authenticate(builder)
                .map_err(|_| failed())?;
            serde_json::to_value(state)?
        };
        state["challenge"] = saved["challenge"].clone();
        let mut state: AuthenticationState = serde_json::from_value(state)?;
        state.set_allowed_credentials(credentials.into_iter().map(|(_, c)| c).collect());
        let response: PublicKeyCredential =
            serde_json::from_value(b.credential).map_err(|_| failed())?;
        let result = wa
            .authenticate_credential(&response, &state)
            .map_err(|_| failed())?;
        if result.backup_eligible() != original.backup_eligible
            || ((original.counter != 0 || result.counter() != 0)
                && result.counter() <= original.counter)
        {
            return Err(failed());
        }
        stored["authenticator"]["signCount"] = json!(result.counter());
        stored["flags"]["backupState"] = json!(result.backup_state());
        sqlx::query("UPDATE passkeys SET credential=$1,last_used_at=now() WHERE credential_id=$2 AND account_id=$3").bind(stored).bind(&id).bind(&p.account).execute(&mut *tx).await?;
        if let Some(flow) = flow_hash {
            let tag=sqlx::query("UPDATE passkey_app_flows SET account_id=$1,credential_id=$2 WHERE id_hash=$3 AND browser_hash=$4 AND account_id IS NULL AND (reset_binding IS NULL OR reset_binding->>'account'=$1) AND expires_at>clock_timestamp()").bind(&p.account).bind(id).bind(flow).bind(digest(browser)).execute(&mut *tx).await?;
            if tag.rows_affected() != 1 {
                return Err(Error::Protocol(400, "passkey_expired"));
            }
            tx.commit().await?;
            return Ok(json_response(200, json!({"ok":true,"email":p.email})));
        }
        let (tokens, web) = self.create_session(&mut tx, p, "웹 브라우저", true).await?;
        tx.commit().await?;
        self.cookie(ctx, &web);
        Ok(json_response(
            200,
            json!({"account_id":tokens.account_id,"device_id":tokens.device_id,"email":tokens.email,"is_admin":tokens.is_admin}),
        ))
    }
    pub async fn passkey_list(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        self.passkey_config()?;
        let password: bool =
            sqlx::query_scalar("SELECT password_hash<>'' FROM accounts WHERE id=$1")
                .bind(&p.account)
                .fetch_one(&self.db)
                .await?;
        let rows=sqlx::query("SELECT credential_id,name,created_at,last_used_at FROM passkeys WHERE account_id=$1 AND rp_id=$2 ORDER BY created_at").bind(&p.account).bind(self.rp()).fetch_all(&self.db).await?;
        let mut list = Vec::new();
        for r in rows {
            list.push(json!({"id":URL_SAFE_NO_PAD.encode(r.try_get::<Vec<u8>,_>("credential_id")?),"name":r.try_get::<String,_>("name")?,"created_at":r.try_get::<DateTime<Utc>,_>("created_at")?,"last_used_at":r.try_get::<Option<DateTime<Utc>>,_>("last_used_at")?}));
        }
        Ok(json_response(
            200,
            json!({"passkeys":list,"has_password":password}),
        ))
    }
    pub async fn passkey_delete(&self, ctx: &mut Context, id: &str) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let id = URL_SAFE_NO_PAD
            .decode(id)
            .ok()
            .filter(|v| !v.is_empty() && v.len() <= 1024)
            .ok_or(Error::Protocol(400, "invalid_request"))?;
        let mut tx = self.lock(&p, false).await?;
        self.passkey_config()?;
        let allowed:bool=sqlx::query_scalar("SELECT password_hash<>'' OR EXISTS(SELECT 1 FROM passkeys WHERE account_id=$1 AND rp_id=$2 AND credential_id<>$3) FROM accounts WHERE id=$1").bind(&p.account).bind(self.rp()).bind(&id).fetch_one(&mut *tx).await?;
        if !allowed {
            return Err(Error::Protocol(409, "last_login_method"));
        }
        let tag = sqlx::query(
            "DELETE FROM passkeys WHERE credential_id=$1 AND account_id=$2 AND rp_id=$3",
        )
        .bind(id)
        .bind(&p.account)
        .bind(self.rp())
        .execute(&mut *tx)
        .await?;
        if tag.rows_affected() != 1 {
            return Err(Error::Protocol(404, "not_found"));
        }
        tx.commit().await?;
        Ok(json_response(200, json!({"ok":true})))
    }
    pub async fn passkey_start(&self, ctx: &mut Context) -> Result<Response> {
        self.passkey_config()?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            device_name: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            code_challenge: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        if !URL_SAFE_NO_PAD
            .decode(&b.code_challenge)
            .is_ok_and(|v| v.len() == 32)
            || b.device_name.trim().is_empty()
            || b.device_name.len() > 100
        {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        self.rate(ctx, &format!("passkey-start:{}", ctx.ip), 60)
            .await?;
        let flow = token();
        sqlx::query(
            "INSERT INTO passkey_app_flows(id_hash,challenge,device_name) VALUES($1,$2,$3)",
        )
        .bind(digest(&flow))
        .bind(b.code_challenge)
        .bind(b.device_name)
        .execute(&self.db)
        .await?;
        Ok(json_response(
            200,
            json!({"flow":flow,"authorization_url":format!("{}/passkeys/app?flow={flow}",self.origin),"expires_in":600}),
        ))
    }
    pub async fn passkey_page(&self, ctx: &mut Context) -> Result<Response> {
        let flow = url::form_urlencoded::parse(ctx.query.as_bytes())
            .find(|(k, _)| k == "flow")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        if !passkey_token(&flow) {
            return Err(Error::Protocol(400, "passkey_expired"));
        }
        if ctx.header("host") != self.origin.split_once("://").unwrap().1 {
            return Ok(self.redirect(&format!("/passkeys/app?flow={flow}")));
        }
        let browser = self.browser_start(ctx);
        let tag=sqlx::query("UPDATE passkey_app_flows SET browser_hash=$2 WHERE id_hash=$1 AND (browser_hash IS NULL OR browser_hash=$2) AND account_id IS NULL AND expires_at>now()").bind(digest(flow)).bind(digest(browser)).execute(&self.db).await?;
        if tag.rows_affected() != 1 {
            return Err(Error::Protocol(400, "passkey_expired"));
        }
        let mut response = Response::new(Body::from(include_str!("../passkeys.html")));
        response
            .headers_mut()
            .insert("content-type", "text/html; charset=utf-8".parse().unwrap());
        Ok(response)
    }
    pub async fn passkey_app_info(&self, ctx: &mut Context) -> Result<Response> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            flow: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        let row=sqlx::query("SELECT device_name,reset_binding,(SELECT email FROM accounts WHERE id=reset_binding->>'account') AS email FROM passkey_app_flows WHERE id_hash=$1 AND browser_hash=$2 AND account_id IS NULL AND expires_at>now()").bind(digest(b.flow)).bind(digest(self.browser(ctx))).fetch_optional(&self.db).await?.ok_or(Error::Protocol(400,"passkey_expired"))?;
        Ok(json_response(
            200,
            json!({"device_name":row.get::<String,_>("device_name"),"purpose":if row.get::<Option<Value>,_>("reset_binding").is_some() {"e2ee-reset"} else {"login"},"email":row.get::<Option<String>,_>("email")}),
        ))
    }
    pub async fn passkey_exchange(&self, ctx: &mut Context) -> Result<Response> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            flow: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            code_verifier: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        if !passkey_token(&b.flow) || !passkey_token(&b.code_verifier) {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let mut tx = self.db.begin().await?;
        let row=sqlx::query("SELECT challenge,device_name,account_id FROM passkey_app_flows WHERE id_hash=$1 AND reset_binding IS NULL AND expires_at>now()").bind(digest(&b.flow)).fetch_optional(&mut *tx).await?.ok_or(Error::Protocol(400,"passkey_expired"))?;
        let challenge: String = row.try_get("challenge")?;
        if !pkce_matches(&challenge, &b.code_verifier) {
            return Err(Error::Protocol(400, "passkey_expired"));
        }
        let account: Option<String> = row.try_get("account_id")?;
        let Some(account) = account else {
            return Ok(json_response(200, json!({"pending":true})));
        };
        let name: String = row.try_get("device_name")?;
        let row = sqlx::query("SELECT id,email,is_admin FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(&account)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Protocol(400, "passkey_expired"))?;
        let p = Principal {
            account,
            email: row.try_get("email")?,
            admin: row.try_get("is_admin")?,
            device: String::new(),
            token: String::new(),
            web: false,
            device_key: false,
        };
        let active:Option<String>=sqlx::query_scalar("SELECT account_id FROM passkey_app_flows WHERE id_hash=$1 AND reset_binding IS NULL AND account_id=$2 AND credential_id IS NOT NULL AND expires_at>now() FOR UPDATE").bind(digest(&b.flow)).bind(&p.account).fetch_optional(&mut *tx).await?;
        if active.is_none() {
            return Err(Error::Protocol(400, "passkey_expired"));
        }
        let (tokens, _) = self.create_session(&mut tx, p, &name, true).await?;
        sqlx::query("DELETE FROM passkey_app_flows WHERE id_hash=$1")
            .bind(digest(b.flow))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json_response(200, serde_json::to_value(tokens)?))
    }
}
