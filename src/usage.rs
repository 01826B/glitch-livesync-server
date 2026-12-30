use crate::{admin::works_sql, engine::Result, server::Server};
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

pub const REFRESH: Duration = Duration::from_secs(300);
const FRESH: Duration = Duration::from_secs(60);
const RESCAN: Duration = Duration::from_secs(24 * 3600);
const ROW: &str = "28";

pub struct View {
    at: Instant,
    pub generated_at: DateTime<Utc>,
    pub read_chapters: i64,
    pub bytes: HashMap<String, i64>,
}
#[derive(Default)]
struct Part {
    mark: String,
    read_chapters: i64,
    bytes: i64,
}
#[derive(Default)]
struct Parts {
    accounts: HashMap<String, Part>,
    scanned: Option<Instant>,
}
#[derive(Default)]
pub struct Usage {
    parts: tokio::sync::Mutex<Parts>,
    view: std::sync::Mutex<Option<Arc<View>>>,
}

async fn read(db: &mut PgConnection, accounts: Vec<String>) -> Result<HashMap<String, Part>> {
    let mut parts: HashMap<String, Part> = HashMap::new();
    let chapters = format!(
        "{} SELECT account_id,sum(read_chapters)::bigint AS read_chapters FROM works GROUP BY account_id",
        works_sql("=ANY($1)")
    );
    for row in sqlx::query(&chapters)
        .bind(&accounts)
        .fetch_all(&mut *db)
        .await?
    {
        parts
            .entry(row.try_get("account_id")?)
            .or_default()
            .read_chapters = row.try_get("read_chapters")?;
    }
    for (table, columns) in [
        (
            "sync_entities",
            "pg_column_size(id)+pg_column_size(account_id)+pg_column_size(state)",
        ),
        (
            "sync_keys",
            "pg_column_size(account_id)+pg_column_size(key)+pg_column_size(entity_id)",
        ),
    ] {
        let bytes = format!(
            "SELECT account_id,sum({ROW}+{columns})::bigint AS bytes FROM {table} WHERE account_id=ANY($1) GROUP BY account_id"
        );
        for row in sqlx::query(&bytes)
            .bind(&accounts)
            .fetch_all(&mut *db)
            .await?
        {
            parts.entry(row.try_get("account_id")?).or_default().bytes +=
                row.try_get::<i64, _>("bytes")?;
        }
    }
    Ok(parts)
}

async fn small_tables(db: &mut PgConnection) -> Result<HashMap<String, i64>> {
    let tables = sqlx::query("SELECT format('%I',c.relname) AS name,CASE WHEN c.relname='accounts' THEN 't.id' WHEN bool_or(a.attname='account_id') THEN 't.account_id' ELSE 'd.account_id' END AS owner,string_agg(format('COALESCE(pg_column_size(t.%I),0)',a.attname),'+') AS columns FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped WHERE c.relnamespace=current_schema()::regnamespace AND c.relkind='r' AND c.relname NOT IN ('sync_entities','sync_keys') GROUP BY c.relname HAVING c.relname='accounts' OR bool_or(a.attname IN ('account_id','device_id'))")
        .fetch_all(&mut *db)
        .await?;
    let mut parts = Vec::new();
    for table in tables {
        let name: String = table.try_get("name")?;
        let owner: String = table.try_get("owner")?;
        let columns: String = table.try_get("columns")?;
        let devices = if owner.starts_with("d.") {
            " JOIN devices d ON d.id=t.device_id"
        } else {
            ""
        };
        parts.push(format!(
            "SELECT {owner} AS account_id,sum({ROW}+{columns}) AS bytes FROM {name} t{devices} GROUP BY 1"
        ));
    }
    let query = format!(
        "SELECT account_id,sum(bytes)::bigint AS bytes FROM ({}) t WHERE account_id IS NOT NULL GROUP BY 1",
        parts.join(" UNION ALL ")
    );
    let mut bytes = HashMap::new();
    for row in sqlx::query(&query)
        .persistent(false)
        .fetch_all(&mut *db)
        .await?
    {
        bytes.insert(row.try_get("account_id")?, row.try_get("bytes")?);
    }
    Ok(bytes)
}

impl Server {
    pub(crate) fn usage_view(&self) -> Option<Arc<View>> {
        self.usage.view.lock().unwrap().clone()
    }
    pub(crate) async fn usage(&self, wait: bool) -> Result<Arc<View>> {
        let view = self.usage_view();
        match view {
            Some(view) if view.at.elapsed() < FRESH => Ok(view),
            Some(view) if !wait => {
                let server = self.clone();
                tokio::spawn(async move {
                    let Ok(mut parts) = server.usage.parts.try_lock() else {
                        return;
                    };
                    if let Err(e) = server.reread(&mut parts).await {
                        eprintln!("usage: {e}");
                    }
                });
                Ok(view)
            }
            _ => {
                let mut parts = self.usage.parts.lock().await;
                match self.usage_view() {
                    Some(view) if view.at.elapsed() < FRESH => Ok(view),
                    _ => self.reread(&mut parts).await,
                }
            }
        }
    }
    pub async fn refresh_usage(&self) -> Result<()> {
        let mut parts = self.usage.parts.lock().await;
        self.reread(&mut parts).await.map(|_| ())
    }
    async fn reread(&self, parts: &mut Parts) -> Result<Arc<View>> {
        let mut tx = self.db.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT set_config('enable_sort','off',true),set_config('work_mem','64MB',true),set_config('jit','off',true),set_config('plan_cache_mode','force_custom_plan',true),set_config('statement_timeout','60s',true)")
            .execute(&mut *tx)
            .await?;
        let generated_at = Utc::now();
        let marks: HashMap<String, String> = sqlx::query_as::<_, (String, String)>("SELECT a.id,concat_ws(' ',s.epoch,s.library_epoch,s.revision,s.floor,s.library_works,s.synced_chapters,s.read_chapters) FROM accounts a LEFT JOIN sync_accounts s ON s.account_id=a.id")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
        let rescan = parts.scanned.is_none_or(|at| at.elapsed() >= RESCAN);
        let changed: Vec<String> = marks
            .iter()
            .filter(|(id, mark)| {
                rescan
                    || parts
                        .accounts
                        .get(*id)
                        .is_none_or(|part| part.mark != **mark)
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut fresh = HashMap::new();
        let step = if changed.len() * 4 > marks.len() {
            changed.len()
        } else {
            1
        };
        for accounts in changed.chunks(step.max(1)) {
            fresh.extend(read(&mut tx, accounts.to_vec()).await?);
        }
        let mut bytes = small_tables(&mut tx).await?;
        tx.commit().await?;
        parts.accounts.retain(|id, _| marks.contains_key(id));
        for id in changed {
            let mut part = fresh.remove(&id).unwrap_or_default();
            part.mark = marks[&id].clone();
            parts.accounts.insert(id, part);
        }
        if rescan {
            parts.scanned = Some(Instant::now());
        }
        let mut read_chapters = 0;
        for (id, part) in &parts.accounts {
            *bytes.entry(id.clone()).or_default() += part.bytes;
            read_chapters += part.read_chapters;
        }
        let view = Arc::new(View {
            at: Instant::now(),
            generated_at,
            read_chapters,
            bytes,
        });
        *self.usage.view.lock().unwrap() = Some(view.clone());
        Ok(view)
    }
}
