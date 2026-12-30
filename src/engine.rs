use crate::protocol::{Clock, EntityKey, digest, go_json, integer, opaque_id, token};
use crate::value::valid_value;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mutation {
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub id: String,
    #[serde(deserialize_with = "crate::protocol::null_default")]
    pub device_seq: String,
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub device_seq: String,
    pub revision: String,
    pub value: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Field {
    pub revision: String,
    pub value: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub candidates: BTreeMap<String, Candidate>,
}
impl Default for Field {
    fn default() -> Self {
        Self {
            revision: "0".into(),
            value: Value::Null,
            candidates: BTreeMap::new(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    pub entity: EntityKey,
    pub generation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub work_generation: String,
    pub read_generation: String,
    pub revision: String,
    pub lifecycle_revision: String,
    pub deleted: bool,
    pub fields: BTreeMap<String, Field>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<EntityKey>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ack {
    pub id: String,
    pub status: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_id: Option<String>,
}
#[derive(Debug)]
pub enum Error {
    Protocol(u16, &'static str),
    Storage(sqlx::Error),
    Json(serde_json::Error),
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

fn known_media(value: &Value) -> Option<&str> {
    value["item_type"]
        .as_str()
        .filter(|v| ["manga", "anime", "novel"].contains(v))
}

pub struct Batch {
    pub account: String,
    pub device: String,
    states: HashMap<String, Option<Arc<Entity>>>,
    pub entities: HashMap<String, Arc<Entity>>,
    stored: HashSet<String>,
    acks: HashMap<String, (Vec<u8>, Ack)>,
    media_conflicts: HashSet<String>,
    lenient: bool,
}
impl Batch {
    pub async fn new(
        db: &mut PgConnection,
        account: &str,
        device: &str,
        mutations: &[Mutation],
        lenient: bool,
    ) -> Result<Self> {
        let mut b = Self {
            account: account.into(),
            device: device.into(),
            states: HashMap::new(),
            entities: HashMap::new(),
            stored: HashSet::new(),
            acks: HashMap::new(),
            media_conflicts: HashSet::new(),
            lenient,
        };
        let mut keys = HashSet::new();
        for m in mutations {
            if let Some(k) = m.entity.normalized(lenient) {
                keys.insert(k.key());
                if k.kind == "chapter" {
                    keys.insert(
                        EntityKey {
                            kind: "work".into(),
                            source_key: k.source_key,
                            work_url: String::new(),
                            url: k.work_url,
                        }
                        .key(),
                    );
                }
            }
        }
        let keys: Vec<_> = keys.into_iter().collect();
        for key in &keys {
            b.states.insert(key.clone(), None);
        }
        let rows=sqlx::query("SELECT k.key,e.state FROM sync_keys k JOIN sync_entities e ON e.account_id=k.account_id AND e.id=k.entity_id WHERE k.account_id=$1 AND k.key=ANY($2)").bind(account).bind(&keys).fetch_all(&mut *db).await?;
        for row in rows {
            let (key, state): (String, Value) = (row.try_get("key")?, row.try_get("state")?);
            b.stored.insert(key.clone());
            b.states
                .insert(key, Some(Arc::new(serde_json::from_value(state)?)));
        }
        let mut media = HashMap::<String, String>::new();
        for m in mutations {
            if m.entity.kind != "work" || m.field != "metadata" || m.operation != "set" {
                continue;
            }
            let Some(key) = m.entity.normalized(lenient) else {
                continue;
            };
            let value: Value = m
                .value
                .as_ref()
                .map(|v| serde_json::from_str(v.get()))
                .transpose()?
                .unwrap_or(Value::Null);
            if !valid_value("work", "metadata", &value) {
                continue;
            }
            let Some(incoming) = known_media(&value) else {
                continue;
            };
            let existing = b.states.get(&key.key()).and_then(Option::as_deref);
            if existing.is_some_and(|s| s.deleted || s.generation != m.generation) {
                continue;
            }
            let identity = existing.map_or_else(|| key.key(), |s| s.entity.key());
            let stored = existing
                .and_then(|s| s.fields.get("metadata"))
                .and_then(|f| known_media(&f.value));
            if stored.is_some_and(|old| old != incoming)
                || media.get(&identity).is_some_and(|old| old != incoming)
            {
                b.media_conflicts.insert(identity.clone());
            }
            media.insert(identity, incoming.into());
        }
        Ok(b)
    }
    pub async fn load(
        &mut self,
        db: &mut PgConnection,
        key: &EntityKey,
    ) -> Result<Option<Arc<Entity>>> {
        let key = key.key();
        if !self.states.contains_key(&key) {
            let raw:Option<Value>=sqlx::query_scalar("SELECT e.state FROM sync_keys k JOIN sync_entities e ON e.account_id=k.account_id AND e.id=k.entity_id WHERE k.account_id=$1 AND k.key=$2").bind(&self.account).bind(&key).fetch_optional(db).await?;
            self.states.insert(
                key.clone(),
                raw.map(serde_json::from_value).transpose()?.map(Arc::new),
            );
        }
        Ok(self.states[&key].clone())
    }
    fn save_ack(&mut self, ack: Ack, hash: Vec<u8>) -> Ack {
        self.acks.insert(ack.id.clone(), (hash, ack.clone()));
        ack
    }
    fn save_state(&mut self, state: Entity) {
        let state = Arc::new(state);
        for key in std::iter::once(&state.entity).chain(state.aliases.iter()) {
            self.states.insert(key.key(), Some(state.clone()));
        }
        self.entities.insert(state.id.clone(), state);
    }
    pub async fn flush(&self, db: &mut PgConnection) -> Result<()> {
        let mut ids = Vec::new();
        let mut states = Vec::new();
        let mut keys = Vec::new();
        let mut key_ids = Vec::new();
        for (id, state) in &self.entities {
            ids.push(id.clone());
            states.push(sqlx::types::Json(state));
            for key in std::iter::once(&state.entity).chain(state.aliases.iter()) {
                let key = key.key();
                if !self.stored.contains(&key) {
                    keys.push(key);
                    key_ids.push(id.clone());
                }
            }
        }
        if !ids.is_empty() {
            sqlx::query("INSERT INTO sync_entities(account_id,id,state) SELECT $1,id,state FROM unnest($2::text[],$3::jsonb[]) AS v(id,state) ON CONFLICT(account_id,id) DO UPDATE SET state=excluded.state").bind(&self.account).bind(&ids).bind(states).execute(&mut *db).await?;
        }
        if !keys.is_empty() {
            sqlx::query("INSERT INTO sync_keys SELECT $1,key,id FROM unnest($2::text[],$3::text[]) AS v(key,id) ON CONFLICT DO NOTHING").bind(&self.account).bind(keys).bind(key_ids).execute(&mut *db).await?;
        }
        Ok(())
    }
    pub async fn apply(
        &mut self,
        db: &mut PgConnection,
        c: &mut Clock,
        m: &Mutation,
    ) -> Result<Ack> {
        let mut ack = Ack {
            id: m.id.clone(),
            status: "invalid".into(),
            revision: "0".into(),
            reason: String::new(),
            state_id: None,
        };
        if !opaque_id(&m.id) {
            return Ok(ack);
        }
        if m.field.starts_with("preference.client.e2ee.") {
            ack.reason = "e2ee_sas_required".into();
            return Ok(ack);
        }
        let hash = digest([self.device.as_bytes(), b":", &go_json(m)?].concat());
        if let Some((previous, saved)) = self.acks.get(&m.id) {
            if *previous != hash {
                return Err(Error::Protocol(409, "mutation_id_reused"));
            }
            return Ok(saved.clone());
        }
        macro_rules! done {
            () => {
                return Ok(self.save_ack(ack, hash))
            };
        }
        let Some(mut key) = m.entity.normalized(self.lenient) else {
            ack.reason = "invalid_mutation".into();
            done!();
        };
        let seq = integer(&m.device_seq).unwrap_or(0);
        if seq < 1
            || integer(&m.generation).unwrap_or(0) < 1
            || integer(&m.base_revision).is_none()
            || m.observed_at.len() > 64
        {
            ack.reason = "invalid_mutation".into();
            done!();
        }
        let mut parsed: Value = m
            .value
            .as_ref()
            .map(|v| serde_json::from_str(v.get()))
            .transpose()?
            .unwrap_or(Value::Null);
        let value = &parsed;
        if key.kind == "settings"
            && key.url == "glitch"
            && (m.operation != "set"
                || !m.field.starts_with("preference.")
                || value.as_object().is_none_or(|o| o.len() != 1)
                || !crate::settings::valid_setting(
                    m.field.strip_prefix("preference.").unwrap_or(""),
                    &value["value"],
                ))
        {
            ack.reason = "invalid_field".into();
            done!();
        }
        if key.kind == "settings"
            && key.url == "reader"
            && m.operation == "set"
            && ![
                "preference.reader_mode",
                "preference.reader_direction",
                "preference.scale_type",
                "preference.show_page_number",
                "preference.smooth_page_transition",
                "preference.sni_fragmentation",
                "preference.ignore_certificate_errors",
            ]
            .contains(&m.field.as_str())
        {
            ack.reason = "invalid_field".into();
            done!();
        }
        if m.operation == "set" {
            if m.value.as_ref().is_some_and(|v| v.get().len() > 131072)
                || !valid_value(&key.kind, &m.field, value)
            {
                ack.reason = "invalid_field".into();
                done!();
            }
        } else if !["delete", "readd", "alias"].contains(&m.operation.as_str())
            || m.field != "lifecycle"
        {
            done!();
        }
        let parent = if key.kind == "chapter" {
            let parent = self
                .load(
                    db,
                    &EntityKey {
                        kind: "work".into(),
                        source_key: key.source_key.clone(),
                        url: key.work_url.clone(),
                        work_url: String::new(),
                    },
                )
                .await?;
            let Some(parent) = parent else {
                ack.reason = "missing_work".into();
                done!();
            };
            key.work_url = parent.entity.url.clone();
            Some(parent)
        } else {
            None
        };
        let loaded = self.load(db, &key).await?;
        let owner = parent
            .as_ref()
            .or(loaded.as_ref())
            .map(|s| s.entity.key())
            .unwrap_or_else(|| key.key());
        if self.media_conflicts.contains(&owner) {
            ack.status = "conflict".into();
            ack.reason = "media_mismatch".into();
            if let Some(state) = loaded {
                ack.revision = state.revision.clone();
                ack.state_id = Some(state.id.clone());
            }
            done!();
        }
        let fresh = loaded.is_none();
        let mut state = loaded.map_or_else(
            || Entity {
                id: token(),
                entity: key.clone(),
                generation: "1".into(),
                work_generation: String::new(),
                read_generation: "1".into(),
                revision: "0".into(),
                lifecycle_revision: "0".into(),
                deleted: false,
                fields: BTreeMap::new(),
                aliases: Vec::new(),
            },
            Arc::unwrap_or_clone,
        );
        if fresh && m.operation != "set" {
            ack.reason = "missing_entity".into();
            done!();
        }
        ack.revision = state.revision.clone();
        macro_rules! state_done {
            () => {{
                ack.state_id = Some(state.id);
                done!();
            }};
        }
        if let Some(parent) = parent {
            if parent.deleted || m.work_generation != parent.generation {
                ack.status = "stale_deleted".into();
                state_done!();
            }
            if !fresh && state.work_generation != m.work_generation {
                if m.base_revision != "0" || m.generation != "1" || m.operation != "set" {
                    ack.status = "stale_deleted".into();
                    state_done!();
                }
                state.generation = "1".into();
                state.read_generation = "1".into();
                state.lifecycle_revision = "0".into();
                state.deleted = false;
                state.fields.clear();
            }
            state.work_generation = m.work_generation.clone();
        }
        if state.generation != m.generation || (state.deleted && m.operation != "readd") {
            ack.status = "stale_deleted".into();
            state_done!();
        }
        if key.kind == "work"
            && m.field == "metadata"
            && m.operation == "set"
            && known_media(&parsed).is_none()
            && let Some(media) = state
                .fields
                .get("metadata")
                .and_then(|f| known_media(&f.value))
        {
            parsed["item_type"] = json!(media);
        }
        let value = &parsed;
        let glitch = key.kind == "settings" && key.url == "glitch";
        if glitch {
            crate::settings::seed_entries(&mut state.fields);
            if value["value"].is_null()
                && crate::settings::is_entry(&m.field)
                && !state.fields.contains_key(&m.field)
            {
                ack.status = "accepted".into();
                state_done!();
            }
        }
        let mut field = state.fields.get(&m.field).cloned().unwrap_or_default();
        let revision = if m.field == "lifecycle" {
            state.lifecycle_revision.clone()
        } else {
            field.revision.clone()
        };
        ack.revision = revision.clone();
        if m.field == "read_state" && value["generation"] != state.read_generation {
            ack.status = "conflict".into();
            ack.reason = "stale_read_generation".into();
            state_done!();
        }
        let mut conflict = m.base_revision != revision && !glitch;
        if m.operation == "set" && equal_json(value, &field.value) && m.field != "read_state" {
            if m.field == "progress" {
                conflict = false;
            } else {
                ack.status = "accepted".into();
                state_done!();
            }
        }
        if conflict && m.field != "progress" {
            ack.status = "conflict".into();
            ack.reason = "base_revision".into();
            state_done!();
        }
        if glitch && !crate::settings::entry_allowed(&state.fields, &m.field, value) {
            ack.reason = "invalid_field".into();
            state_done!();
        }
        if m.operation == "readd" && !state.deleted {
            ack.reason = "invalid_lifecycle".into();
            state_done!();
        }
        if m.operation == "alias" {
            let Ok(alias) = serde_json::from_value::<EntityKey>(value.clone()) else {
                state_done!();
            };
            let Some(alias) = alias.normalized(self.lenient) else {
                ack.reason = "invalid_alias".into();
                state_done!();
            };
            if alias.kind != key.kind
                || alias.source_key != key.source_key
                || alias.work_url != key.work_url
            {
                ack.reason = "invalid_alias".into();
                state_done!();
            }
            let existing = self.load(db, &alias).await?;
            if existing.as_ref().is_some_and(|s| s.id != state.id) {
                return Err(Error::Protocol(409, "identity_conflict"));
            }
            if existing.is_none() {
                if state.aliases.len() >= 32 {
                    ack.reason = "alias_limit".into();
                    state_done!();
                }
                state.aliases.push(alias);
            }
        }
        c.advance()?;
        let next = c.revision.to_string();
        let mut latest = next.clone();
        ack.status = "accepted".into();
        match m.operation.as_str() {
            "delete" => {
                state.deleted = true;
                state.lifecycle_revision = next.clone();
                state.fields.clear();
            }
            "readd" => {
                state.deleted = false;
                state.generation = increment(&state.generation)?;
                state.read_generation = increment(&state.read_generation)?;
                state.lifecycle_revision = next.clone();
            }
            "alias" => state.lifecycle_revision = next.clone(),
            "set" => {
                if m.field == "progress" {
                    field.candidates.insert(
                        self.device.clone(),
                        Candidate {
                            device_seq: m.device_seq.clone(),
                            revision: next.clone(),
                            value: value.clone(),
                        },
                    );
                    if field.candidates.len() > 20 {
                        let oldest = field
                            .candidates
                            .iter()
                            .min_by_key(|(_, v)| integer(&v.revision).unwrap_or(0))
                            .map(|(k, _)| k.clone())
                            .unwrap();
                        field.candidates.remove(&oldest);
                    }
                }
                if conflict {
                    ack.status = "conflict".into();
                    ack.reason = "base_revision".into();
                } else {
                    field.revision = next.clone();
                    field.value = value.clone();
                    if m.field == "read_state" && value["read"] == false {
                        state.read_generation = increment(&state.read_generation)?;
                        field.value = json!({"read":false,"generation":state.read_generation});
                    }
                }
                state.fields.insert(m.field.clone(), field);
                if glitch
                    && crate::settings::reconcile_entries(
                        &mut state.fields,
                        &m.field,
                        &next,
                        integer(&m.base_revision).unwrap_or(0),
                    )
                {
                    c.advance()?;
                    latest = c.revision.to_string();
                    if let Some(whole) = state.fields.get_mut(&m.field) {
                        whole.revision = latest.clone();
                    }
                }
            }
            _ => unreachable!(),
        }
        state.revision = latest;
        ack.revision = if conflict { revision } else { next.clone() };
        if state.lifecycle_revision == "0" {
            state.lifecycle_revision = next;
        }
        ack.state_id = Some(state.id.clone());
        self.save_state(state);
        done!();
    }
}
fn increment(s: &str) -> Result<String> {
    integer(s)
        .and_then(|n| n.checked_add(1))
        .map(|n| n.to_string())
        .ok_or(Error::Protocol(503, "unavailable"))
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

fn equal_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal_json(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, a)| b.get(k).is_some_and(|b| equal_json(a, b)))
        }
        _ => a == b,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_json_equality() {
        assert!(equal_json(&json!({"position":1}), &json!({"position":1.0})));
        assert!(!equal_json(&json!([1]), &json!([2.0])));
    }
}
