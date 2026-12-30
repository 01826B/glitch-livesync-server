use crate::{
    engine::{Batch, Error, Result},
    protocol::{go_json, opaque_id, token},
    server::{Context, Server, json_response},
    sync::{Group, SyncRequest, clock},
};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Input {
    #[serde(deserialize_with = "crate::protocol::null_default")]
    action: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    id: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    part: i32,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    count: i32,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    batch: SyncRequest,
}
impl Server {
    pub async fn replace_library(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let b: Input = ctx.decode(1 << 20, true).await?;
        let lenient = ctx.lenient();
        if !opaque_id(&b.id) {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let mut part = b.part;
        let mut reason = String::new();
        ctx.log("action", if b.action.is_empty() { "_" } else { &b.action });
        if b.action == "upload" {
            ctx.log("part", b.part);
            if !b.batch.id.is_empty() {
                ctx.log("request_hash", crate::protocol::request_hash(&b.batch.id));
            }
        }
        if b.action == "commit" {
            ctx.log("count", b.count);
        }
        let result: Result<Value> = async {
            let _permit = if b.action == "commit" {
                Some(self.replacements.clone().try_acquire_owned().map_err(|_| {
                    reason = "replacement_busy".into();
                    ctx.retry("2");
                    Error::Protocol(429, "busy")
                })?)
            } else {
                None
            };
            let mut tx = self.lock(&p, false).await?;
            let mut c = clock(&mut tx, &p.account).await?;
            let mut current: String =
                sqlx::query_scalar("SELECT library_epoch FROM sync_accounts WHERE account_id=$1")
                    .bind(&p.account)
                    .fetch_one(&mut *tx)
                    .await?;
            if b.action == "begin" {
                sqlx::query("DELETE FROM sync_library_replacements_glitch WHERE account_id=$1 AND (expires_at<now() OR (device_id=$2 AND id<>$3 AND committed_epoch=''))").bind(&p.account).bind(&p.device).bind(&b.id).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO sync_library_replacements_glitch(account_id,id,device_id,base_epoch) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(&p.account).bind(&b.id).bind(&p.device).bind(&current).execute(&mut *tx).await?;
            }
            let row=sqlx::query("SELECT device_id,base_epoch,committed_epoch FROM sync_library_replacements_glitch WHERE account_id=$1 AND id=$2 AND expires_at>now()").bind(&p.account).bind(&b.id).fetch_optional(&mut *tx).await?;
            let row = row
                .filter(|r| r.get::<String, _>("device_id") == p.device)
                .ok_or_else(|| {
                    reason = "expired_or_other_device".into();
                    Error::Protocol(409, "replacement_expired")
                })?;
            let committed: String = row.try_get("committed_epoch")?;
            if !committed.is_empty() {
                if b.action != "commit" && b.action != "begin" {
                    return Err(Error::Protocol(409, "replacement_committed"));
                }
                return Ok(json!({"library_epoch":committed,"committed":true}));
            }
            if row.try_get::<String, _>("base_epoch")? != current {
                return Err(Error::Protocol(409, "library_replaced"));
            }
            match b.action.as_str() {
                "begin" => {}
                "abort" => {
                    sqlx::query(
                        "DELETE FROM sync_library_replacements_glitch WHERE account_id=$1 AND id=$2",
                    )
                    .bind(&p.account)
                    .bind(&b.id)
                    .execute(&mut *tx)
                    .await?;
                }
                "upload" => {
                    if !(0..512).contains(&b.part) {
                        reason = "part_out_of_range".into();
                        return Err(Error::Protocol(413, "replacement_too_large"));
                    }
                    let mut count = 0;
                    for g in &b.batch.groups {
                        if g.entity.normalized(lenient).is_none() {
                            reason = "invalid_identity".into();
                            return Err(Error::Protocol(400, "invalid_replacement"));
                        }
                        if !["work", "chapter", "category"].contains(&g.entity.kind.as_str()) {
                            reason = format!("unsupported_kind:{}", g.entity.kind);
                            return Err(Error::Protocol(400, "invalid_batch"));
                        }
                        if g.changes.is_empty() {
                            reason = "empty_group".into();
                            return Err(Error::Protocol(400, "invalid_batch"));
                        }
                        for v in &g.changes {
                            count += 1;
                            if !v.device_seq.is_empty()
                                || !opaque_id(&v.id)
                                || v.observed_at.len() > 64
                            {
                                reason = "invalid_mutation".into();
                                return Err(Error::Protocol(400, "invalid_replacement"));
                            }
                            if v.operation != "set"
                                || !crate::value::valid_value(
                                    &g.entity.kind,
                                    &v.field,
                                    &v.value
                                        .as_ref()
                                        .map(|r| serde_json::from_str::<Value>(r.get()))
                                        .transpose()?
                                        .unwrap_or(Value::Null),
                                )
                            {
                                reason = format!("invalid_field:{}.{}", g.entity.kind, v.field);
                                return Err(Error::Protocol(400, "invalid_batch"));
                            }
                        }
                    }
                    if count == 0 || count > 1000 {
                        reason = format!("bad_change_count:{count}");
                        return Err(Error::Protocol(400, "invalid_batch"));
                    }
                    let raw = go_json(&b.batch.groups)?;
                    let raw = crate::storage::pack(&raw).map_err(|_|Error::Protocol(503,"unavailable"))?;
                    let previous:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM sync_library_parts_glitch WHERE account_id=$1 AND replacement_id=$2 AND part=$3").bind(&p.account).bind(&b.id).bind(b.part).fetch_optional(&mut *tx).await?;
                    if previous.is_some_and(|p| p != raw) {
                        reason = "part_payload_differs".into();
                        return Err(Error::Protocol(409, "batch_id_reused"));
                    }
                    sqlx::query(
                        "INSERT INTO sync_library_parts_glitch VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                    )
                    .bind(&p.account)
                    .bind(&b.id)
                    .bind(b.part)
                    .bind(raw)
                    .execute(&mut *tx)
                    .await?;
                }
                "commit" => {
                    let r=sqlx::query("SELECT count(*) AS count,COALESCE(max(part),-1) AS last FROM sync_library_parts_glitch WHERE account_id=$1 AND replacement_id=$2").bind(&p.account).bind(&b.id).fetch_one(&mut *tx).await?;
                    let count: i64 = r.try_get("count")?;
                    let last: i32 = r.try_get("last")?;
                    if !(0..=512).contains(&b.count)
                        || count != i64::from(b.count)
                        || i64::from(last) != count - 1
                    {
                        reason = format!("staged={count} last={last} want={}", b.count);
                        return Err(Error::Protocol(409, "replacement_incomplete"));
                    }
                    let mut kept: Vec<String> = Vec::new();
                    if !lenient {
                        for row in sqlx::query("SELECT id,state FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,kind}' IN ('work','chapter')").bind(&p.account).fetch_all(&mut *tx).await? {
                            if crate::v3::hidden(&row.try_get("state")?) {
                                kept.push(row.try_get("id")?);
                            }
                        }
                    }
                    sqlx::query("DELETE FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,kind}'<>'settings' AND NOT (id=ANY($2))")
                        .bind(&p.account)
                        .bind(&kept)
                        .execute(&mut *tx)
                        .await?;
                    let mut sequence = 0i64;
                    for i in 0..b.count {
                        part = i;
                        let raw:Vec<u8>=sqlx::query_scalar("SELECT payload FROM sync_library_parts_glitch WHERE account_id=$1 AND replacement_id=$2 AND part=$3").bind(&p.account).bind(&b.id).bind(i).fetch_one(&mut *tx).await?;
                        let raw = if raw.starts_with(&[0x1f,0x8b]) { crate::storage::unpack(&raw,1<<20).map_err(|_|Error::Protocol(503,"unavailable"))? } else { raw };
                        let groups: Vec<Group> = serde_json::from_slice(&raw)?;
                        let mut mutations = Vec::new();
                        for g in groups {
                            for mut m in g.mutations() {
                                sequence += 1;
                                m.device_seq = sequence.to_string();
                                m.generation = "1".into();
                                m.base_revision = "0".into();
                                mutations.push(m);
                            }
                        }
                        let mut batch = Batch::new(&mut tx, &p.account, &p.device, &mutations, lenient).await?;
                        for mut m in mutations {
                            if let Some(key) = m.entity.normalized(lenient)
                                && let Some(state) = batch.load(&mut tx, &key).await?
                            {
                                if let Some(field) = state.fields.get(&m.field) {
                                    m.base_revision = field.revision.clone();
                                }
                                if m.field == "read_state"
                                    && let Some(raw) = &m.value
                                {
                                    let mut value: Value = serde_json::from_str(raw.get())?;
                                    value["generation"] = json!(state.read_generation);
                                    m.value = Some(serde_json::value::to_raw_value(&value)?);
                                }
                            }
                            let ack = batch.apply(&mut tx, &mut c, &m).await?;
                            if ack.status != "accepted" {
                                reason = if ack.reason.is_empty() {
                                    ack.status
                                } else {
                                    ack.reason
                                };
                                return Err(Error::Protocol(400, "invalid_replacement"));
                            }
                        }
                        batch.flush(&mut tx).await?;
                    }
                    sqlx::query("DELETE FROM sync_entities c WHERE c.account_id=$1 AND c.id=ANY($2) AND c.state#>>'{entity,kind}'='chapter' AND NOT EXISTS (SELECT 1 FROM sync_entities w WHERE w.account_id=$1 AND w.state#>>'{entity,kind}'='work' AND w.state#>>'{entity,source_key}'=c.state#>>'{entity,source_key}' AND w.state#>>'{entity,url}'=c.state#>>'{entity,work_url}')")
                        .bind(&p.account)
                        .bind(&kept)
                        .execute(&mut *tx)
                        .await?;
                    c.epoch = token();
                    c.key = token();
                    c.advance()?;
                    current = token();
                    sqlx::query("UPDATE sync_accounts SET epoch=$2,cursor_key=$3,revision=$4,floor=$4,library_epoch=$5 WHERE account_id=$1").bind(&p.account).bind(&c.epoch).bind(&c.key).bind(c.revision).bind(&current).execute(&mut *tx).await?;
                    sqlx::query("UPDATE sync_library_replacements_glitch SET committed_epoch=$3 WHERE account_id=$1 AND id=$2").bind(&p.account).bind(&b.id).bind(&current).execute(&mut *tx).await?;
                    sqlx::query(
                        "DELETE FROM sync_library_parts_glitch WHERE account_id=$1 AND replacement_id=$2",
                    )
                    .bind(&p.account)
                    .bind(&b.id)
                    .execute(&mut *tx)
                    .await?;
                }
                _ => return Err(Error::Protocol(400, "invalid_request")),
            }
            if b.action != "abort" {
                sqlx::query("UPDATE sync_library_replacements_glitch SET expires_at=now()+interval '24 hours' WHERE account_id=$1 AND id=$2").bind(&p.account).bind(&b.id).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            if b.action == "commit" {
                self.notify(&p.account, "", &c.cursor_v3(&p.account));
            }
            Ok(json!({"library_epoch":current,"committed":b.action=="commit","part":b.part.to_string()}))
        }.await;
        match result {
            Ok(value) => {
                if value.get("committed").and_then(Value::as_bool) == Some(true) {
                    ctx.log("committed", 1);
                }
                Ok(json_response(200, value))
            }
            Err(e) => {
                let (status, code) = match e {
                    Error::Protocol(s, c) => (s, c),
                    other => {
                        eprintln!("library replacement storage failure: {other:?}");
                        reason = "storage_error".into();
                        ctx.retry("5");
                        (503, "unavailable")
                    }
                };
                if !reason.is_empty() {
                    ctx.log("reason", &reason);
                }
                Ok(json_response(
                    status,
                    json!({"error":code,"replacement_id":b.id,"action":b.action,"part":part,"reason":reason}),
                ))
            }
        }
    }
}
