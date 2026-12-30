use crate::{
    engine::{Error, Result},
    server::{Context, Server, json_response},
};
use axum::response::Response;
use serde_json::{Value, json};
macro_rules! page {
    ($name:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/", $name))
    };
}
pub(crate) use page;
impl Server {
    pub async fn dispatch(&self, ctx: &mut Context) -> Result<Response> {
        let path = ctx.path.clone();
        let method = if ctx.method == "HEAD" {
            "GET"
        } else {
            &ctx.method
        }
        .to_string();
        let matches = |pattern: &str| {
            if let Some(prefix) = pattern.strip_suffix("{id}") {
                path.strip_prefix(prefix)
                    .is_some_and(|id| !id.is_empty() && !id.contains('/'))
            } else {
                path == pattern
            }
        };
        let allowed: Vec<_> = ROUTES
            .iter()
            .filter(|(_, p)| matches(p))
            .map(|(m, _)| *m)
            .collect();
        if allowed.is_empty() {
            return Err(Error::Protocol(404, "not_found"));
        }
        if !allowed.contains(&method.as_str()) {
            ctx.response_headers
                .insert("allow", allowed.join(", ").parse().unwrap());
            return Err(Error::Protocol(405, "method_not_allowed"));
        }
        if path == "/"
            && self.origin.starts_with("https://")
            && ctx.header("host") != self.origin.trim_start_matches("https://")
        {
            return Ok(self.redirect("/"));
        }
        let route = path
            .strip_prefix("/api/live/v3/web/")
            .or_else(|| path.strip_prefix("/api/live/v3/"))
            .unwrap_or(&path);
        match (method.as_str(), route) {
            ("GET", "/") => asset(ctx, "text/html", page!("account.html")),
            ("GET", "/account.js") => asset(ctx, "text/javascript", page!("account.js")),
            ("GET", "/account.css") => asset(ctx, "text/css", page!("account.css")),
            ("GET", "/passkeys.js") => asset(ctx, "text/javascript", page!("passkeys.js")),
            ("GET", "/passkeys/app") => self.passkey_page(ctx).await,
            ("GET", "/health") => {
                sqlx::query("SELECT 1").execute(&self.db).await?;
                Ok(json_response(
                    200,
                    json!({"ok":true,"protocol":3,"version":version(),"commit":commit()}),
                ))
            }
            ("POST", "push") => self.push_v3(ctx).await,
            ("POST", "pull") => self.pull_v3(ctx).await,
            ("POST", "snapshot") => self.snapshot_v3(ctx).await,
            ("POST", "replace-library") => self.replace_library(ctx).await,
            ("GET", "events") => self.events(ctx).await,
            ("GET", "info") => Ok(json_response(200, self.info())),
            ("POST", "register") => self.register(ctx).await,
            ("POST", "login") => self.login(ctx).await,
            ("POST", "refresh") => self.refresh(ctx).await,
            ("POST", "logout") => self.revoke(ctx, "").await,
            ("POST", "device-key") => self.device_key(ctx).await,
            ("GET", "account") => self.account(ctx).await,
            ("PATCH", "account") => self.change_account(ctx, "rename").await,
            ("DELETE", "account") => self.change_account(ctx, "delete").await,
            ("POST", "password") => self.change_account(ctx, "password").await,
            ("GET", "devices") => self.devices(ctx).await,
            ("PATCH", "devices/current") => self.rename_device(ctx).await,
            ("GET", "summary") => self.summary(ctx).await,
            ("GET", "traffic") => self.traffic_stats(ctx).await,
            ("GET", "works") => self.works(ctx).await,
            ("DELETE", "works") => self.delete_work(ctx).await,
            ("GET", "passkeys") => self.passkey_list(ctx).await,
            ("POST", "passkeys/start") => self.passkey_start(ctx).await,
            ("POST", "passkeys/exchange") => self.passkey_exchange(ctx).await,
            ("POST", "passkeys/app") => self.passkey_app_info(ctx).await,
            ("POST", "passkeys/register/begin" | "passkeys/login/begin") => {
                self.passkey_begin(ctx).await
            }
            ("POST", "passkeys/register/finish" | "passkeys/login/finish") => {
                self.passkey_finish(ctx).await
            }
            ("GET", "admin/accounts") => self.admin_accounts(ctx).await,
            ("GET", "admin/insights") => self.admin_insights(ctx).await,
            (method, route) => {
                if let Some(action) = route.strip_prefix("e2ee-fresh/") {
                    self.e2ee(ctx, action).await
                } else if route.starts_with("e2ee/") {
                    self.authenticate(ctx).await?;
                    Err(Error::Protocol(410, "e2ee_fresh_required"))
                } else if let Some(id) = route.strip_prefix("admin/accounts/") {
                    if method == "DELETE" {
                        self.admin_delete(ctx, id).await
                    } else {
                        self.admin_account(ctx, id).await
                    }
                } else if let Some(id) = route.strip_prefix("devices/") {
                    self.revoke(ctx, id).await
                } else if let Some(id) = route.strip_prefix("passkeys/") {
                    self.passkey_delete(ctx, id).await
                } else {
                    Err(Error::Protocol(404, "not_found"))
                }
            }
        }
    }
    fn info(&self) -> Value {
        let mut capabilities = CAPABILITIES.to_vec();
        if self.passkey_config().is_ok() {
            capabilities.extend(["passkeys", "e2ee_reset_passkey_v1"]);
        }
        capabilities.extend([
            "e2ee_sas_v1",
            "e2ee_fresh_v1",
            "e2ee_reset_v1",
            "e2ee_state_known_v1",
        ]);
        json!({"protocol":3,"protocols":[3],"version":version(),"commit":commit(),"capabilities":capabilities,"sync_ready":true})
    }
}
pub(crate) fn asset(ctx: &Context, content_type: &str, body: &str) -> Result<Response> {
    let mut response = crate::sync::respond(ctx, body.into())?;
    response.headers_mut().insert(
        "content-type",
        format!("{content_type}; charset=utf-8").parse().unwrap(),
    );
    Ok(response)
}
pub fn version() -> &'static str {
    option_env!("VERSION").unwrap_or("dev")
}
pub fn commit() -> &'static str {
    option_env!("COMMIT").unwrap_or("unknown")
}

const CAPABILITIES: &[&str] = &[
    "accounts",
    "snapshots",
    "events",
    "aliases",
    "account_works",
    "device_keys",
    "sync_v3",
    "settings_groups",
    "extended_settings",
    "extension_preferences",
    "library_replace",
    "manga_upscale",
    "realcugan",
    "realesrgan",
    "library_update",
    "reader_keys",
    "detail_visibility",
    "device_names",
    "login_id",
    "remote_upscale",
    "janai",
    "glitch_settings_2",
    "extension_reading",
    "extension_upscale",
    "reader_both_edges",
    "page_translate",
    "title_reader_settings",
    "browse_layout",
    "client_settings",
    "neural_engine",
    "janai_span",
    "extension_versions",
    "custom_cover",
    "extension_exit",
    "traffic_stats",
    "setting_entries",
    "browse_pins",
    "lenient_identity",
    "progress_delta_v1",
    "compact_receipt_v1",
    "ws_changes_v1",
    "field_delta_v1",
    "snapshot_kinds_v1",
];

const ROUTES: &[(&str, &str)] = &[
    ("POST", "/api/live/v3/e2ee-fresh/state"),
    ("POST", "/api/live/v3/e2ee-fresh/request"),
    ("POST", "/api/live/v3/e2ee-fresh/challenge"),
    ("POST", "/api/live/v3/e2ee-fresh/reveal"),
    ("POST", "/api/live/v3/e2ee-fresh/answer"),
    ("POST", "/api/live/v3/e2ee-fresh/confirm"),
    ("POST", "/api/live/v3/e2ee-fresh/approve"),
    ("POST", "/api/live/v3/e2ee-fresh/reject"),
    ("POST", "/api/live/v3/e2ee-fresh/cancel"),
    ("POST", "/api/live/v3/e2ee-fresh/commit"),
    ("POST", "/api/live/v3/e2ee-fresh/reset"),
    ("POST", "/api/live/v3/e2ee-fresh/reset-start"),
    ("POST", "/api/live/v3/e2ee-fresh/reset-exchange"),
    ("POST", "/api/live/v3/e2ee-fresh/reset-cancel"),
    ("POST", "/api/live/v3/e2ee/state"),
    ("POST", "/api/live/v3/e2ee/request"),
    ("POST", "/api/live/v3/e2ee/challenge"),
    ("POST", "/api/live/v3/e2ee/reveal"),
    ("POST", "/api/live/v3/e2ee/answer"),
    ("POST", "/api/live/v3/e2ee/confirm"),
    ("POST", "/api/live/v3/e2ee/approve"),
    ("POST", "/api/live/v3/e2ee/reject"),
    ("POST", "/api/live/v3/e2ee/cancel"),
    ("POST", "/api/live/v3/e2ee/commit"),
    ("POST", "/api/live/v3/login"),
    ("POST", "/api/live/v3/device-key"),
    ("POST", "/api/live/v3/push"),
    ("POST", "/api/live/v3/pull"),
    ("POST", "/api/live/v3/snapshot"),
    ("POST", "/api/live/v3/replace-library"),
    ("GET", "/api/live/v3/web/admin/insights"),
    ("GET", "/api/live/v3/web/admin/accounts"),
    ("GET", "/api/live/v3/web/admin/accounts/{id}"),
    ("DELETE", "/api/live/v3/web/admin/accounts/{id}"),
    ("GET", "/api/live/v3/info"),
    ("GET", "/api/live/v3/summary"),
    ("GET", "/api/live/v3/traffic"),
    ("GET", "/api/live/v3/web/traffic"),
    ("GET", "/api/live/v3/works"),
    ("DELETE", "/api/live/v3/works"),
    ("GET", "/api/live/v3/events"),
    ("GET", "/health"),
    ("POST", "/api/live/v3/register"),
    ("POST", "/api/live/v3/refresh"),
    ("GET", "/api/live/v3/account"),
    ("POST", "/api/live/v3/password"),
    ("PATCH", "/api/live/v3/account"),
    ("DELETE", "/api/live/v3/account"),
    ("GET", "/api/live/v3/devices"),
    ("PATCH", "/api/live/v3/devices/current"),
    ("DELETE", "/api/live/v3/devices/{id}"),
    ("POST", "/api/live/v3/logout"),
    ("POST", "/api/live/v3/web/register"),
    ("POST", "/api/live/v3/web/login"),
    ("GET", "/api/live/v3/web/account"),
    ("POST", "/api/live/v3/web/password"),
    ("PATCH", "/api/live/v3/web/account"),
    ("DELETE", "/api/live/v3/web/account"),
    ("GET", "/api/live/v3/web/devices"),
    ("GET", "/api/live/v3/web/summary"),
    ("DELETE", "/api/live/v3/web/devices/{id}"),
    ("POST", "/api/live/v3/web/logout"),
    ("GET", "/"),
    ("GET", "/account.js"),
    ("GET", "/account.css"),
    ("POST", "/api/live/v3/passkeys/start"),
    ("POST", "/api/live/v3/passkeys/exchange"),
    ("GET", "/passkeys/app"),
    ("GET", "/passkeys.js"),
    ("GET", "/api/live/v3/web/passkeys"),
    ("DELETE", "/api/live/v3/web/passkeys/{id}"),
    ("POST", "/api/live/v3/web/passkeys/register/begin"),
    ("POST", "/api/live/v3/web/passkeys/register/finish"),
    ("POST", "/api/live/v3/web/passkeys/login/begin"),
    ("POST", "/api/live/v3/web/passkeys/login/finish"),
    ("POST", "/api/live/v3/web/passkeys/app"),
];
