use crate::{
    auth::login_id,
    crypto::check_password_blocking,
    engine::{Batch, Error, Result},
    protocol::EntityKey,
    server::{Context, Server, json_response},
    sync::{check_epoch, clock},
};
use axum::response::Response;
use chrono::{DateTime, Duration, DurationRound, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};
const WORKS: &str = r#"WITH chapters AS MATERIALIZED (
 SELECT account_id,state#>>'{entity,source_key}' AS source_key,state#>>'{entity,work_url}' AS url,state->>'work_generation' AS generation,
 count(*) AS synced_chapters,count(*) FILTER (WHERE state#>>'{fields,read_state,value,read}'='true') AS read_chapters,
 bool_or(state#>>'{fields,read_state,value,read}'='true' OR COALESCE((state#>>'{fields,progress,value,position}')::numeric,0)>0 OR COALESCE(state#>>'{fields,history,value,at}','')<>'') AS reading
 FROM sync_entities WHERE account_id<OWNER> AND state->>'deleted'='false' AND state#>>'{entity,kind}'='chapter' GROUP BY 1,2,3,4
), works AS (
 SELECT w.account_id,w.state#>>'{entity,source_key}' AS source_key,w.state#>>'{entity,url}' AS url,
 NULLIF(btrim(w.state#>>'{fields,metadata,value,name}'),'') AS name,COALESCE(w.state#>>'{fields,metadata,value,source_name}','') AS source_name,
 w.state#>>'{fields,favorite,value}'='true' AS favorite,COALESCE(c.synced_chapters,0) AS synced_chapters,COALESCE(c.read_chapters,0) AS read_chapters,(COALESCE(c.reading,false) OR COALESCE(w.state#>>'{fields,history,value,at}','')<>'') AS reading
 FROM sync_entities w LEFT JOIN chapters c ON c.account_id=w.account_id AND c.source_key=w.state#>>'{entity,source_key}' AND c.url=w.state#>>'{entity,url}' AND c.generation=w.state->>'generation'
 WHERE w.account_id<OWNER> AND w.state->>'deleted'='false' AND w.state#>>'{entity,kind}'='work')"#;
pub(crate) fn works_sql(owner: &str) -> String {
    WORKS.replace("<OWNER>", owner)
}
pub async fn grant_admin(
    db: &PgPool,
    username: &str,
    password: &str,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let account: Option<(String, String, String)> =
        sqlx::query_as("SELECT id,email,password_hash FROM accounts WHERE email=$1")
            .bind(login_id(username))
            .fetch_optional(db)
            .await?;
    let (id, name, hash) = account.ok_or("username or password is incorrect")?;
    if !check_password_blocking(password.into(), hash).await? {
        return Err("username or password is incorrect".into());
    }
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE server_state SET admin_claimed=true WHERE singleton")
        .execute(&mut *tx)
        .await?;
    let granted = sqlx::query(
        "UPDATE accounts SET is_admin=true WHERE id=$1 AND NOT EXISTS(SELECT 1 FROM accounts WHERE is_admin)",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if granted.rows_affected() != 1 {
        return Err("an administrator already exists".into());
    }
    tx.commit().await?;
    Ok(name)
}
fn param(ctx: &Context, key: &str) -> String {
    url::form_urlencoded::parse(ctx.query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}
fn page(ctx: &Context) -> Result<i64> {
    let s = param(ctx, "page");
    if s.is_empty() {
        return Ok(0);
    }
    s.parse::<i64>()
        .ok()
        .filter(|n| (0..=1000000).contains(n))
        .ok_or(Error::Protocol(400, "invalid_request"))
}
impl Server {
    async fn summary_for(&self, account: &str) -> Result<Value> {
        let (library_works, synced_chapters, read_chapters): (i64, i64, i64) = sqlx::query_as(
            "SELECT library_works,synced_chapters,read_chapters FROM sync_accounts WHERE account_id=$1",
        )
        .bind(account)
        .fetch_optional(&self.db)
        .await?
        .unwrap_or_default();
        Ok(
            json!({"library_works":library_works,"synced_chapters":synced_chapters,"read_chapters":read_chapters}),
        )
    }
    pub async fn summary(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        Ok(json_response(200, self.summary_for(&p.account).await?))
    }
    pub async fn works(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let page = page(ctx)?;
        let query = format!(
            "{} SELECT source_key,url,COALESCE(max(name),url) AS name,max(source_name) AS source_name,count(*) AS accounts,count(*) FILTER (WHERE favorite) AS favorites,count(*) FILTER (WHERE reading) AS readers,sum(synced_chapters)::bigint AS synced_chapters,sum(read_chapters)::bigint AS read_chapters FROM works GROUP BY source_key,url ORDER BY read_chapters DESC,synced_chapters DESC,name,source_key,url LIMIT 51 OFFSET $2",
            works_sql("=$1")
        );
        let rows = sqlx::query(&query)
            .bind(&p.account)
            .bind(page * 50)
            .fetch_all(&self.db)
            .await?;
        let more = rows.len() > 50;
        let mut works = Vec::new();
        for r in rows.into_iter().take(50) {
            works.push(json!({"source_key":r.try_get::<String,_>("source_key")?,"url":r.try_get::<String,_>("url")?,"name":r.try_get::<String,_>("name")?,"source_name":r.try_get::<String,_>("source_name")?,"accounts":r.try_get::<i64,_>("accounts")?,"favorites":r.try_get::<i64,_>("favorites")?,"readers":r.try_get::<i64,_>("readers")?,"synced_chapters":r.try_get::<i64,_>("synced_chapters")?,"read_chapters":r.try_get::<i64,_>("read_chapters")?}));
        }
        Ok(json_response(200, json!({"works":works,"has_more":more})))
    }
    pub async fn delete_work(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            library_epoch: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            source_key: String,
            #[serde(deserialize_with = "crate::protocol::null_default")]
            url: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        let key = EntityKey {
            kind: "work".into(),
            source_key: b.source_key,
            url: b.url,
            work_url: String::new(),
        }
        .normalized(true)
        .ok_or(Error::Protocol(400, "invalid_request"))?;
        let mut tx = self.lock(&p, false).await?;
        check_epoch(&mut tx, &p.account, &b.library_epoch).await?;
        let mut batch = Batch::new(&mut tx, &p.account, &p.device, &[], true).await?;
        let Some(work) = batch.load(&mut tx, &key).await? else {
            return Ok(json_response(200, json!({"ok":true,"removed":0})));
        };
        let mut c = clock(&mut tx, &p.account).await?;
        let removed:i64=sqlx::query_scalar("WITH targets AS MATERIALIZED (SELECT id FROM sync_entities WHERE account_id=$1 AND (id=$2 OR (state#>>'{entity,kind}'='chapter' AND state#>>'{entity,source_key}'=$3 AND state#>>'{entity,work_url}'=$4))), entities AS (DELETE FROM sync_entities WHERE account_id=$1 AND id IN (SELECT id FROM targets) RETURNING id) SELECT count(*) FROM entities").bind(&p.account).bind(work.id).bind(work.entity.source_key).bind(work.entity.url).fetch_one(&mut *tx).await?;
        c.advance()?;
        sqlx::query("UPDATE sync_accounts SET revision=$2,floor=$2 WHERE account_id=$1")
            .bind(&p.account)
            .bind(c.revision)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.notify(&p.account, "", &c.cursor_v3(&p.account));
        Ok(json_response(200, json!({"ok":true,"removed":removed})))
    }
    async fn account_row(&self, row: &PgRow) -> Result<Value> {
        let id: String = row.try_get("id")?;
        let mut account = self.summary_for(&id).await?;
        account.as_object_mut().unwrap().remove("library_works");
        account["id"] = json!(id);
        account["email"] = json!(row.try_get::<String, _>("email")?);
        account["is_admin"] = json!(row.try_get::<bool, _>("is_admin")?);
        account["created_at"] = json!(row.try_get::<DateTime<Utc>, _>("created_at")?);
        Ok(account)
    }
    pub async fn admin_accounts(&self, ctx: &mut Context) -> Result<Response> {
        self.authenticate_admin(ctx).await?;
        let page = page(ctx)?;
        let rows = sqlx::query("SELECT id,email,is_admin,created_at FROM accounts ORDER BY created_at,id LIMIT 50 OFFSET $1")
            .bind(page * 50)
            .fetch_all(&self.db)
            .await?;
        let mut accounts = Vec::new();
        for row in &rows {
            accounts.push(self.account_row(row).await?);
        }
        self.traffic.flush(&self.db).await?;
        let ids: Vec<&str> = accounts.iter().filter_map(|a| a["id"].as_str()).collect();
        let recent =
            crate::traffic::recent(&self.db, Some(&ids), crate::traffic::offset(&ctx.query)?)
                .await?;
        let usage = self.usage_view();
        for account in &mut accounts {
            let id = account["id"].as_str().unwrap_or("");
            let (today, week) = recent.get(id).copied().unwrap_or_default();
            let bytes = usage.as_ref().and_then(|u| u.bytes.get(id).copied());
            account["traffic_today"] = json!(today);
            account["traffic_week"] = json!(week);
            account["storage_bytes"] = json!(bytes);
        }
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts")
            .fetch_one(&self.db)
            .await?;
        Ok(json_response(
            200,
            json!({"has_more":page*50+(accounts.len() as i64)<total,"accounts":accounts,"total":total}),
        ))
    }
    pub async fn admin_account(&self, ctx: &mut Context, id: &str) -> Result<Response> {
        self.authenticate_admin(ctx).await?;
        let row = sqlx::query("SELECT id,email,is_admin,created_at FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_optional(&self.db)
            .await?
            .ok_or(Error::Protocol(404, "not_found"))?;
        let account = self.account_row(&row).await?;
        let devices = self.active_devices(id, "").await?;
        let traffic = self
            .traffic_for(id, 30, crate::traffic::offset(&ctx.query)?)
            .await?;
        let until = Utc::now();
        let from = until
            .duration_trunc(Duration::hours(1))
            .expect("hour is a valid span")
            - Duration::hours(23);
        let hours: Vec<_> = (0..24)
            .map(|i| json!({"hour":from+Duration::hours(i),"changes":0}))
            .collect();
        Ok(json_response(
            200,
            json!({"account":account,"active_sessions":devices.len(),"sessions":devices,"from":from,"until":until,"changes":0,"hourly_changes":hours,"activity_available":false,"traffic":traffic}),
        ))
    }
    pub async fn admin_delete(&self, ctx: &mut Context, id: &str) -> Result<Response> {
        let p = self.authenticate_admin(ctx).await?;
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Input {
            #[serde(deserialize_with = "crate::protocol::null_default")]
            email: String,
        }
        let b: Input = ctx.decode(8192, false).await?;
        let email = login_id(&b.email).ok_or(Error::Protocol(400, "invalid_request"))?;
        let mut tx = self.lock(&p, false).await?;
        let admin: bool = sqlx::query_scalar("SELECT is_admin FROM accounts WHERE id=$1")
            .bind(&p.account)
            .fetch_one(&mut *tx)
            .await?;
        if !admin {
            return Err(Error::Protocol(403, "forbidden"));
        }
        let row = sqlx::query("SELECT email,is_admin FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Protocol(404, "not_found"))?;
        if row.try_get::<bool, _>("is_admin")? {
            return Err(Error::Protocol(409, "admin_protected"));
        }
        if email != row.try_get::<String, _>("email")? {
            return Err(Error::Protocol(409, "account_mismatch"));
        }
        sqlx::query("DELETE FROM accounts WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.close_live(id, "");
        Ok(json_response(200, json!({"ok":true})))
    }
    pub async fn admin_insights(&self, ctx: &mut Context) -> Result<Response> {
        self.authenticate_admin(ctx).await?;
        self.traffic.flush(&self.db).await?;
        let recent =
            crate::traffic::recent(&self.db, None, crate::traffic::offset(&ctx.query)?).await?;
        let (today, week) = recent
            .values()
            .fold((0, 0), |sum, n| (sum.0 + n.0, sum.1 + n.1));
        let view = self.usage(param(ctx, "refresh") == "1").await?;
        Ok(json_response(
            200,
            json!({"summary":{"read_chapters":view.read_chapters,"traffic_today":today,"traffic_week":week},"generated_at":view.generated_at}),
        ))
    }
}
