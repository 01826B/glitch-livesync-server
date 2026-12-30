use crate::{
    engine::{Error, Mutation, Result},
    protocol::{Clock, EntityKey, token},
    server::Context,
};
use axum::{body::Body, response::Response};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Change {
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub id: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub device_seq: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub field: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub base_revision: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub operation: String,
    #[serde(
        deserialize_with = "crate::protocol::raw_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub value: Option<Box<serde_json::value::RawValue>>,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub observed_at: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Group {
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub entity: EntityKey,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub generation: String,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub work_generation: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub changes: Vec<Change>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyncRequest {
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub library_epoch: String,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub id: String,
    #[serde(
        skip_serializing_if = "String::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub sequence: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub cursor: String,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "crate::protocol::null_default"
    )]
    pub groups: Vec<Group>,
}
impl Group {
    pub fn mutations(&self) -> Vec<Mutation> {
        self.changes
            .iter()
            .map(|c| Mutation {
                id: c.id.clone(),
                device_seq: c.device_seq.clone(),
                entity: self.entity.clone(),
                generation: self.generation.clone(),
                work_generation: self.work_generation.clone(),
                field: c.field.clone(),
                base_revision: c.base_revision.clone(),
                operation: c.operation.clone(),
                value: c.value.clone(),
                observed_at: c.observed_at.clone(),
            })
            .collect()
    }
}
pub async fn clock(db: &mut PgConnection, account: &str) -> Result<Clock> {
    Ok(library_clock(db, account).await?.0)
}
pub async fn library_clock(db: &mut PgConnection, account: &str) -> Result<(Clock, String)> {
    let query = "SELECT epoch,cursor_key,revision,floor,library_epoch FROM sync_accounts WHERE account_id=$1";
    let r = match sqlx::query(query)
        .bind(account)
        .fetch_optional(&mut *db)
        .await?
    {
        Some(row) => row,
        None => {
            sqlx::query("INSERT INTO sync_accounts(account_id,epoch,cursor_key) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(account).bind(token()).bind(token()).execute(&mut *db).await?;
            sqlx::query(query).bind(account).fetch_one(db).await?
        }
    };
    let clock = Clock {
        epoch: r.try_get("epoch")?,
        key: r.try_get("cursor_key")?,
        revision: r.try_get("revision")?,
        floor: r.try_get("floor")?,
    };
    Ok((clock, r.try_get("library_epoch")?))
}
pub async fn clock_at(db: &mut PgConnection, account: &str, epoch: &str) -> Result<Clock> {
    let (clock, current) = library_clock(db, account).await?;
    if current != epoch {
        return Err(Error::Protocol(409, "library_replaced"));
    }
    Ok(clock)
}
type Pack = fn(&[u8]) -> std::io::Result<Vec<u8>>;
pub(crate) fn respond(ctx: &Context, raw: Vec<u8>) -> Result<Response> {
    packed(ctx, raw, crate::storage::pack)
}
pub(crate) fn respond_states(ctx: &Context, raw: Vec<u8>) -> Result<Response> {
    packed(ctx, raw, crate::storage::pack_states)
}
fn packed(ctx: &Context, raw: Vec<u8>, pack: Pack) -> Result<Response> {
    let mut response = Response::new(Body::empty());
    response
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    response
        .headers_mut()
        .insert("vary", "Accept-Encoding".parse().unwrap());
    let mut gzip = false;
    for encoding in ctx.header("accept-encoding").split(',') {
        let mut parts = encoding.trim().split(';');
        if parts.next() != Some("gzip") {
            continue;
        }
        gzip = true;
        for parameter in parts {
            if let Some(q) = parameter.trim().strip_prefix("q=") {
                gzip = q.parse::<f64>().is_ok_and(|q| q > 0. && q <= 1.);
            }
        }
        break;
    }
    let packed = if gzip && raw.len() > 64 {
        pack(&raw).ok().filter(|packed| packed.len() < raw.len())
    } else {
        None
    };
    let bytes = if let Some(packed) = packed {
        response
            .headers_mut()
            .insert("content-encoding", "gzip".parse().unwrap());
        packed
    } else {
        raw
    };
    response
        .headers_mut()
        .insert("content-length", bytes.len().to_string().parse().unwrap());
    *response.body_mut() = Body::from(bytes);
    Ok(response)
}
