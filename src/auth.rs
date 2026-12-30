use crate::{
    crypto::{check_password_blocking, hash_password_blocking, valid_password},
    engine::{Error, Result},
    protocol::{digest, token, valid_device_key},
    server::{Context, Principal, Server, json_response},
};
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

pub fn login_id(raw: &str) -> Option<String> {
    let s = raw.trim().to_lowercase();
    if s.contains('@') {
        let (local, domain) = s.split_once('@')?;
        let atom = |s: &str| {
            !s.is_empty()
                && !s.starts_with('.')
                && !s.ends_with('.')
                && !s.contains("..")
                && s.chars()
                    .all(|c| (c > ' ' && c != '\u{7f}') && !"()<>[]:;@\\,\"".contains(c))
        };
        let literal = domain
            .strip_prefix('[')
            .and_then(|d| d.strip_suffix(']'))
            .is_some_and(|d| d.parse::<std::net::Ipv4Addr>().is_ok());
        if s.len() > 254 || !s.contains('.') || !atom(local) || (!literal && !atom(domain)) {
            return None;
        }
    } else if !(3..=64).contains(&s.len())
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.".contains(&b))
    {
        return None;
    }
    Some(s)
}
#[derive(Serialize)]
pub struct Session {
    pub account_id: String,
    pub device_id: String,
    pub email: String,
    pub is_admin: bool,
    pub access_token: String,
    pub refresh_token: String,
    pub access_expires: DateTime<Utc>,
    pub refresh_expires: DateTime<Utc>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
}
impl Session {
    fn new(p: &Principal) -> Self {
        Self {
            account_id: p.account.clone(),
            device_id: p.device.clone(),
            email: p.email.clone(),
            is_admin: p.admin,
            access_token: token(),
            refresh_token: token(),
            access_expires: Utc::now() + Duration::minutes(15),
            refresh_expires: Utc::now() + Duration::days(90),
            api_key: String::new(),
        }
    }
}
impl Server {
    pub async fn create_session(
        &self,
        db: &mut PgConnection,
        mut p: Principal,
        name: &str,
        passkey: bool,
    ) -> Result<(Session, String)> {
        p.device = token();
        let mut tokens = Session::new(&p);
        sqlx::query("DELETE FROM devices WHERE account_id=$1 AND (revoked OR (api_hash IS NULL AND (expires_at<now() OR refresh_expires<now())))").bind(&p.account).execute(&mut *db).await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM devices WHERE account_id=$1")
            .bind(&p.account)
            .fetch_one(&mut *db)
            .await?;
        if count >= 20 {
            return Err(Error::Protocol(409, "device_limit"));
        }
        let mut web_token = String::new();
        if p.web {
            web_token = token();
        } else {
            tokens.api_key = format!("ls2_{}", token());
        }
        let web_hash = p.web.then(|| digest(&web_token));
        let api_hash = (!p.web).then(|| digest(&tokens.api_key));
        sqlx::query("INSERT INTO devices(id,account_id,name,access_hash,access_expires,refresh_hash,refresh_expires,expires_at,web_hash,passkey_authenticated_at,api_hash) VALUES($1,$2,$3,$4,$5,$6,$7,$7,$8,$9,$10)").bind(&p.device).bind(&p.account).bind(name).bind(digest(&tokens.access_token)).bind(tokens.access_expires).bind(digest(&tokens.refresh_token)).bind(tokens.refresh_expires).bind(web_hash).bind(passkey.then(Utc::now)).bind(api_hash).execute(db).await?;
        Ok((tokens, web_token))
    }
    pub async fn register(&self, ctx: &mut Context) -> Result<Response> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            email: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            password: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        let email = login_id(&b.email)
            .filter(|_| valid_password(&b.password))
            .ok_or(Error::Protocol(400, "invalid_credentials_format"))?;
        let _permit = self.credential_gate(ctx, &email).await?;
        let hash = hash_password_blocking(b.password).await?;
        sqlx::query("INSERT INTO accounts(id,email,password_hash) VALUES($1,$2,$3) ON CONFLICT(email) DO NOTHING").bind(token()).bind(email).bind(hash).execute(&self.db).await?;
        Ok(json_response(202, json!({"accepted":true})))
    }
    pub async fn login(&self, ctx: &mut Context) -> Result<Response> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            email: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            password: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            device_name: String,
        }
        let mut b: Input = ctx.decode(8192, false).await?;
        if ctx.web() {
            b.device_name = "웹 브라우저".into();
        }
        let email = login_id(&b.email)
            .filter(|_| {
                b.password.len() <= 1024
                    && !b.device_name.trim().is_empty()
                    && b.device_name.len() <= 100
            })
            .ok_or(Error::Protocol(400, "invalid_request"))?;
        let _permit = self.credential_gate(ctx, &email).await?;
        let mut tx = self.db.begin().await?;
        let row =
            sqlx::query("SELECT id,password_hash,is_admin FROM accounts WHERE email=$1 FOR UPDATE")
                .bind(&email)
                .fetch_optional(&mut *tx)
                .await?;
        let encoded = match &row {
            Some(r) => r.try_get::<String, _>("password_hash")?,
            None => self.dummy.clone(),
        };
        let valid = check_password_blocking(b.password, encoded).await?;
        let row = row
            .filter(|_| valid)
            .ok_or(Error::Protocol(401, "invalid_credentials"))?;
        let p = Principal {
            account: row.try_get("id")?,
            device: String::new(),
            email,
            admin: row.try_get("is_admin")?,
            web: ctx.web(),
            device_key: false,
            token: String::new(),
        };
        let (tokens, web_token) = self
            .create_session(&mut tx, p, &b.device_name, false)
            .await?;
        tx.commit().await?;
        if ctx.web() {
            self.cookie(ctx, &web_token);
            Ok(json_response(
                200,
                json!({"account_id":tokens.account_id,"device_id":tokens.device_id,"email":tokens.email,"is_admin":tokens.is_admin}),
            ))
        } else {
            Ok(json_response(200, serde_json::to_value(tokens)?))
        }
    }
    pub async fn refresh(&self, ctx: &mut Context) -> Result<Response> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            refresh_token: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        self.rate(ctx, &format!("refresh-ip:{}", ctx.ip), 300)
            .await?;
        if b.refresh_token.len() != 43 {
            return Err(Error::Protocol(401, "unauthorized"));
        }
        let hash = digest(&b.refresh_token);
        let row=sqlx::query("SELECT account_id,id FROM devices WHERE refresh_hash=$1 UNION ALL SELECT d.account_id,d.id FROM spent_refresh t JOIN devices d ON d.id=t.device_id WHERE t.token_hash=$1 LIMIT 1").bind(&hash).fetch_optional(&self.db).await?.ok_or(Error::Protocol(401,"unauthorized"))?;
        let mut p = Principal {
            account: row.try_get("account_id")?,
            device: row.try_get("id")?,
            email: String::new(),
            admin: false,
            web: false,
            device_key: false,
            token: String::new(),
        };
        let mut tx = self.db.begin().await?;
        let account = sqlx::query("SELECT email,is_admin FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(&p.account)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Protocol(401, "unauthorized"))?;
        p.email = account.try_get("email")?;
        p.admin = account.try_get("is_admin")?;
        let row=sqlx::query("SELECT refresh_hash,revoked,access_expires,refresh_expires,expires_at FROM devices WHERE id=$1 AND account_id=$2 FOR UPDATE").bind(&p.device).bind(&p.account).fetch_optional(&mut *tx).await?.ok_or(Error::Protocol(401,"unauthorized"))?;
        if row.try_get::<bool, _>("revoked")?
            || row.try_get::<DateTime<Utc>, _>("refresh_expires")? < Utc::now()
            || row.try_get::<DateTime<Utc>, _>("expires_at")? < Utc::now()
        {
            return Err(Error::Protocol(401, "unauthorized"));
        }
        use subtle::ConstantTimeEq;
        let derive = |purpose: &str| {
            use hmac::Mac;
            let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(self.rotation.as_bytes())
                .expect("HMAC key");
            mac.update(purpose.as_bytes());
            mac.update(b.refresh_token.as_bytes());
            base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                mac.finalize().into_bytes(),
            )
        };
        let mut tokens = Session::new(&p);
        tokens.access_token = derive("access:");
        tokens.refresh_token = derive("refresh:");
        let current = row.try_get::<Vec<u8>, _>("refresh_hash")?;
        if !bool::from(current.ct_eq(&hash)) {
            let issued = row.try_get::<DateTime<Utc>, _>("access_expires")?;
            if bool::from(current.ct_eq(&digest(&tokens.refresh_token)))
                && issued + Duration::seconds(60) > tokens.access_expires
            {
                tokens.access_expires = issued;
                tokens.refresh_expires = row.try_get("refresh_expires")?;
                return Ok(json_response(200, serde_json::to_value(tokens)?));
            }
            sqlx::query("UPDATE devices SET revoked=true WHERE id=$1 AND account_id=$2")
                .bind(&p.device)
                .bind(&p.account)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            self.close_live(&p.account, &p.device);
            return Err(Error::Protocol(401, "refresh_reused"));
        }
        sqlx::query("INSERT INTO spent_refresh(token_hash,device_id) VALUES($1,$2)")
            .bind(hash)
            .bind(&p.device)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE devices SET access_hash=$1,access_expires=$2,refresh_hash=$3,refresh_expires=$4,expires_at=$4,last_seen=now() WHERE id=$5 AND account_id=$6").bind(digest(&tokens.access_token)).bind(tokens.access_expires).bind(digest(&tokens.refresh_token)).bind(tokens.refresh_expires).bind(&p.device).bind(&p.account).execute(&mut *tx).await?;
        tx.commit().await?;
        self.close_live(&p.account, &p.device);
        Ok(json_response(200, serde_json::to_value(tokens)?))
    }
    pub async fn account(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        Ok(json_response(
            200,
            json!({"account_id":p.account,"device_id":p.device,"email":p.email,"is_admin":p.admin}),
        ))
    }
    pub async fn device_key(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            api_key: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        if !valid_device_key(&b.api_key) {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let mut tx = self.lock(&p, false).await?;
        let tag = sqlx::query(
            "UPDATE devices SET api_hash=$3 WHERE account_id=$1 AND id=$2 AND web_hash IS NULL",
        )
        .bind(&p.account)
        .bind(&p.device)
        .bind(digest(&b.api_key))
        .execute(&mut *tx)
        .await?;
        if tag.rows_affected() != 1 {
            return Err(Error::Protocol(403, "device_required"));
        }
        tx.commit().await?;
        self.close_live(&p.account, &p.device);
        Ok(json_response(200, json!({"ok":true,"device_id":p.device})))
    }
    pub async fn active_devices(&self, account: &str, current: &str) -> Result<Vec<Value>> {
        let rows=sqlx::query("SELECT id,name,last_seen,web_hash IS NOT NULL AS web,api_hash IS NOT NULL AS key,access_expires,LEAST(refresh_expires,expires_at) AS expires FROM devices WHERE account_id=$1 AND NOT revoked AND (api_hash IS NOT NULL OR (refresh_expires>now() AND expires_at>now())) ORDER BY last_seen DESC,id").bind(account).fetch_all(&self.db).await?;
        let mut devices = Vec::new();
        for r in rows {
            let id: String = r.try_get("id")?;
            let web: bool = r.try_get("web")?;
            let key: bool = r.try_get("key")?;
            let mut d = json!({"id":id,"name":r.try_get::<String,_>("name")?,"last_seen":r.try_get::<DateTime<Utc>,_>("last_seen")?,"web":web,"current":id==current});
            d["auth_type"] = json!(if web {
                "web_session"
            } else if key {
                "device_key"
            } else {
                "access_token"
            });
            d["expires_at"] = if !web && key {
                Value::Null
            } else {
                json!(r.try_get::<DateTime<Utc>, _>("expires")?)
            };
            if !web && !key {
                d["access_expires"] = json!(r.try_get::<DateTime<Utc>, _>("access_expires")?);
            }
            devices.push(d);
        }
        Ok(devices)
    }
    pub async fn devices(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        Ok(json_response(
            200,
            json!({"devices":self.active_devices(&p.account,&p.device).await?}),
        ))
    }
    pub async fn rename_device(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            name: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        let name = b.name.trim();
        if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
            return Err(Error::Protocol(400, "invalid_device_name"));
        }
        let mut tx = self.lock(&p, false).await?;
        sqlx::query("UPDATE devices SET name=$1 WHERE account_id=$2 AND id=$3")
            .bind(name)
            .bind(&p.account)
            .bind(&p.device)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(json_response(200, json!({"name":name})))
    }
    pub async fn revoke(&self, ctx: &mut Context, id: &str) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let id = if id.is_empty() { &p.device } else { id };
        let mut tx = self.lock(&p, false).await?;
        let tag = sqlx::query("UPDATE devices SET revoked=true WHERE id=$1 AND account_id=$2")
            .bind(id)
            .bind(&p.account)
            .execute(&mut *tx)
            .await?;
        if tag.rows_affected() != 1 {
            return Err(Error::Protocol(404, "not_found"));
        }
        tx.commit().await?;
        self.close_live(&p.account, id);
        if p.web && id == p.device {
            self.cookie(ctx, "");
        }
        Ok(json_response(200, json!({"ok":true})))
    }
    pub async fn change_account(&self, ctx: &mut Context, action: &str) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Password {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            password: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            new_password: String,
        }
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Rename {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            username: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            password: String,
        }
        let (password, new_password, name) = if action == "rename" {
            let b: Rename = ctx.decode(8192, false).await?;
            let name = login_id(&b.username)
                .filter(|_| b.password.len() <= 1024)
                .ok_or(Error::Protocol(400, "invalid_username"))?;
            (b.password, String::new(), name)
        } else {
            let b: Password = ctx.decode(8192, false).await?;
            if b.password.len() > 1024 || (action == "password" && !valid_password(&b.new_password))
            {
                return Err(Error::Protocol(400, "invalid_password"));
            }
            (b.password, b.new_password, String::new())
        };
        let _permit = self
            .credential_gate(
                ctx,
                if action == "rename" {
                    &p.account
                } else {
                    &p.email
                },
            )
            .await?;
        let mut tx = self.lock(&p, false).await?;
        let encoded: String = sqlx::query_scalar("SELECT password_hash FROM accounts WHERE id=$1")
            .bind(&p.account)
            .fetch_one(&mut *tx)
            .await?;
        if encoded.is_empty() {
            let recent:bool=sqlx::query_scalar("SELECT COALESCE(passkey_authenticated_at>now()-interval '5 minutes',false) FROM devices WHERE id=$1").bind(&p.device).fetch_one(&mut *tx).await?;
            if !recent {
                return Err(Error::Protocol(403, "reauthentication_required"));
            }
        } else if !check_password_blocking(password, encoded).await? {
            return Err(Error::Protocol(
                if action == "rename" { 400 } else { 401 },
                "invalid_credentials",
            ));
        }
        match action {
            "delete" => {
                sqlx::query("DELETE FROM accounts WHERE id=$1")
                    .bind(&p.account)
                    .execute(&mut *tx)
                    .await?;
            }
            "rename" => {
                let result = sqlx::query("UPDATE accounts SET email=$1 WHERE id=$2")
                    .bind(&name)
                    .bind(&p.account)
                    .execute(&mut *tx)
                    .await;
                if result
                    .as_ref()
                    .err()
                    .and_then(|e| e.as_database_error())
                    .is_some_and(|e| e.is_unique_violation())
                {
                    return Err(Error::Protocol(409, "username_exists"));
                }
                result?;
            }
            _ => {
                let hash = hash_password_blocking(new_password).await?;
                sqlx::query("UPDATE accounts SET password_hash=$1 WHERE id=$2")
                    .bind(hash)
                    .bind(&p.account)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        if action == "delete" {
            self.close_live(&p.account, "");
            if p.web {
                self.cookie(ctx, "");
            }
        }
        Ok(json_response(
            200,
            if action == "rename" {
                json!({"account_id":p.account,"email":name})
            } else {
                json!({"ok":true})
            },
        ))
    }
}
