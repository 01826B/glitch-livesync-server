use mangayomi_livesync::{
    admin::grant_admin,
    maintenance,
    server::{self, Server},
    v3,
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
async fn run() -> Result<(), Box<dyn std::error::Error>> {
    if env::args().nth(1).as_deref() == Some("healthcheck") {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut stream = tokio::net::TcpStream::connect("127.0.0.1:8080").await?;
            stream
                .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .await?;
            let mut bytes = [0; 64];
            let n = stream.read(&mut bytes).await?;
            if !bytes[..n].starts_with(b"HTTP/1.1 200 ") {
                return Err(std::io::Error::other("unhealthy"));
            }
            Ok(())
        })
        .await??;
        return Ok(());
    }
    let raw = env::var("PUBLIC_URL").map_err(|_| "PUBLIC_URL must be an absolute origin")?;
    let origin = public_origin(
        &raw,
        env::var("ALLOW_INSECURE_HTTP").as_deref() == Ok("true"),
    )?;
    let dsn = env::var("DATABASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or("DATABASE_URL is required")?;
    let mut database = url::Url::parse(&dsn).map_err(|_| "invalid DATABASE_URL")?;
    let mut max_connections = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(4)
        .max(4);
    let mut parameters = Vec::new();
    for (key, value) in database.query_pairs() {
        if key == "pool_max_conns" {
            max_connections = value
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or("invalid pool_max_conns")?;
        } else {
            parameters.push((key.into_owned(), value.into_owned()));
        }
    }
    database.query_pairs_mut().clear().extend_pairs(parameters);
    let db = PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect(database.as_str())
        .await
        .map_err(|_| "database unavailable")?;
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&db)
        .await
        .map_err(|_| "database schema initialization failed")?;
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(name) = args.first() {
        return command(&db, name, &args[1..]).await;
    }
    serve(db, origin).await
}
async fn command(
    db: &PgPool,
    name: &str,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    match name {
        "grant-admin" => {
            let [username] = args else {
                return Err("usage: grant-admin <username>".into());
            };
            eprint!("Password for {username}: ");
            let mut password = String::new();
            std::io::stdin().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            println!(
                "{} is now the administrator",
                grant_admin(db, username, password).await?
            );
        }
        "retire-v2" => {
            v3::retire_legacy(db).await?;
            println!(
                "Removed v2 history, receipts, snapshots and per-field device sequences; canonical states and v3 receipts preserved"
            );
        }
        "storage-repack" | "storage-unpack" | "migrate-storage" => {
            v3::retire_legacy(db).await?;
        }
        "prune-tombstones" => {
            let dry = args == ["-n"];
            if !dry && !args.is_empty() {
                return Err("usage: prune-tombstones [-n]".into());
            }
            let accounts: Vec<String> =
                sqlx::query_scalar("SELECT account_id FROM sync_accounts ORDER BY account_id")
                    .fetch_all(db)
                    .await?;
            let (mut works, mut chapters) = (0, 0);
            for account in &accounts {
                let (w, c) = maintenance::prune_tombstones(db, account, dry).await?;
                if w + c > 0 {
                    println!("{account} works={w} chapters={c}");
                }
                works += w;
                chapters += c;
            }
            println!(
                "{} {works} tombstoned works and {chapters} chapters across {} accounts",
                if dry { "would remove" } else { "removed" },
                accounts.len()
            );
        }
        "prune-duplicate-sources" => {
            let dry = args.first().is_some_and(|a| a == "-n");
            let rest = &args[usize::from(dry)..];
            if rest.len() != 2 || rest[1].is_empty() {
                return Err("usage: prune-duplicate-sources [-n] <account id or prefix> <source_key substring>".into());
            }
            let accounts: Vec<String> = sqlx::query_scalar(
                "SELECT a.account_id FROM sync_accounts a WHERE a.account_id LIKE $1 || '%' AND EXISTS (SELECT 1 FROM sync_entities e WHERE e.account_id=a.account_id AND e.state#>>'{entity,kind}'='work' AND position($2 in e.state#>>'{entity,source_key}')>0) ORDER BY 1",
            )
            .bind(&rest[0])
            .bind(&rest[1])
            .fetch_all(db)
            .await?;
            if !dry && accounts.len() != 1 {
                return Err(
                    "account prefix must identify exactly one account with works under that source"
                        .into(),
                );
            }
            if accounts.is_empty() {
                println!("no account has works under sources matching {:?}", rest[1]);
            }
            for account in &accounts {
                let report = maintenance::prune_duplicates(db, account, &rest[1], dry).await?;
                println!(
                    "{account} {} {report}",
                    if dry { "would:" } else { "done:" }
                );
            }
        }
        _ => return Err("unknown command".into()),
    }
    Ok(())
}
async fn serve(db: PgPool, origin: String) -> Result<(), Box<dyn std::error::Error>> {
    let maintenance_db = db.clone();
    let maintenance = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        tick.tick().await;
        let mut hour = 0u64;
        loop {
            tick.tick().await;
            hour += 1;
            if let Ok(Err(e)) = tokio::time::timeout(Duration::from_secs(30), async {
                v3::prune(&maintenance_db, !hour.is_multiple_of(24)).await
            })
            .await
            {
                eprintln!("maintenance: {e}");
            }
        }
    });
    v3::retire_legacy(&db).await?;
    let mut server = Server::new(db, origin);
    server.trusted_proxies =
        server::parse_trusted_proxies(&env::var("TRUSTED_PROXIES").unwrap_or_default())?;
    let flusher = server.clone();
    let traffic = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(e) = flusher.traffic.flush(&flusher.db).await {
                eprintln!("traffic: {e}");
            }
            flusher.flush_quiet(600);
        }
    });
    let refresher = server.clone();
    let usage = tokio::spawn(async move {
        let mut tick = tokio::time::interval(mangayomi_livesync::usage::REFRESH);
        loop {
            tick.tick().await;
            if let Err(e) = refresher.refresh_usage().await {
                eprintln!("usage: {e}");
            }
        }
    });
    let addr = env::var("LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("LISTENING {}", listener.local_addr()?);
    let router = server.clone().router();
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let shutdown = async {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("signal handler");
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _=&mut shutdown=>break,
            accepted=listener.accept()=>{
                let(stream,peer)=accepted?;
                let service=router.clone().layer(axum::Extension(axum::extract::ConnectInfo::<SocketAddr>(peer)));
                let watcher=graceful.watcher();
                tokio::spawn(async move {
                    let mut builder=hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new()).http1_only();
                    builder.http1().timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(Duration::from_secs(5)).max_buf_size(16384);
                    let connection=builder.serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(mangayomi_livesync::transport::WriteDeadline::new(stream)),hyper_util::service::TowerToHyperService::new(service));
                    let _=watcher.watch(connection).await;
                });
            }
        }
    }
    server.close_live("", "");
    let _ = tokio::time::timeout(Duration::from_secs(10), graceful.shutdown()).await;
    maintenance.abort();
    traffic.abort();
    usage.abort();
    let _ = tokio::time::timeout(Duration::from_secs(5), server.traffic.flush(&server.db)).await;
    server.flush_quiet(0);
    Ok(())
}

fn public_origin(raw: &str, allow_insecure: bool) -> Result<String, &'static str> {
    const INVALID: &str = "PUBLIC_URL must be an absolute origin";
    let parsed = url::Url::parse(raw).map_err(|_| INVALID)?;
    let (_, rest) = raw.split_once("://").ok_or(INVALID)?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let suffix = &rest[end..];
    if parsed.host_str().is_none()
        || authority.contains('@')
        || (!suffix.is_empty() && suffix != "/")
    {
        return Err(INVALID);
    }
    let host = if authority.starts_with('[') {
        authority
            .get(1..authority.find(']').ok_or(INVALID)?)
            .ok_or(INVALID)?
    } else {
        authority.split(':').next().ok_or(INVALID)?
    };
    let loopback = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && (loopback || allow_insecure)) {
        return Err(
            "PUBLIC_URL requires HTTPS except on loopback or with ALLOW_INSECURE_HTTP=true",
        );
    }
    Ok(format!("{}://{authority}", parsed.scheme()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_validation_precedes_normalization() {
        for raw in [
            "https://host/%2e",
            "https://host/a/..",
            "https://@host",
            "https://host/path",
            "https://host?x=1",
            "https://host#fragment",
            "host",
            "http://127.1",
            "http://remote.example",
        ] {
            assert!(public_origin(raw, false).is_err(), "{raw}");
        }
        assert_eq!(
            public_origin("HTTPS://sync.example/", false).unwrap(),
            "https://sync.example"
        );
        for raw in [
            "http://localhost:8080",
            "http://127.0.0.1",
            "http://[::1]:8080",
        ] {
            assert_eq!(public_origin(raw, false).unwrap(), raw);
        }
        assert!(public_origin("http://remote.example", true).is_ok());
        assert!(public_origin("ftp://host", true).is_err());
    }
}
