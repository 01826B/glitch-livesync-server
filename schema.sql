CREATE TABLE IF NOT EXISTS accounts (
 id text PRIMARY KEY,
 email text UNIQUE NOT NULL,
 password_hash text NOT NULL,
 is_admin boolean NOT NULL DEFAULT false,
 created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS accounts_single_admin ON accounts(is_admin) WHERE is_admin;
CREATE TABLE IF NOT EXISTS e2ee_vaults (
 account_id text PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
 generation bigint NOT NULL CHECK (generation > 0),
 version bigint NOT NULL CHECK (version > 0),
 verify_key text NOT NULL,
 vault text NOT NULL,
 recovery text NOT NULL
);
CREATE TABLE IF NOT EXISTS e2ee_requests (
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 id text NOT NULL,
 generation bigint NOT NULL,
 device_id text NOT NULL,
 session_hash bytea NOT NULL,
 device_key boolean NOT NULL,
 expires bigint NOT NULL,
 public_key text NOT NULL,
 consumed boolean NOT NULL DEFAULT false,
 approval jsonb,
 PRIMARY KEY(account_id,id)
);
CREATE INDEX IF NOT EXISTS e2ee_requests_active ON e2ee_requests(account_id,generation,expires);
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS sas_start jsonb;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS challenge jsonb;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS challenge_session bytea;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS challenge_device_key boolean;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS reveal jsonb;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS answer jsonb;
ALTER TABLE e2ee_requests ADD COLUMN IF NOT EXISTS confirm jsonb;
CREATE TABLE IF NOT EXISTS e2ee_fresh_vaults (
 account_id text PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
 generation bigint NOT NULL CHECK (generation > 0),
 version bigint NOT NULL CHECK (version > 0),
 verify_key text NOT NULL,
 vault text NOT NULL,
 recovery text NOT NULL
);
CREATE TABLE IF NOT EXISTS e2ee_fresh_requests (
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 id text NOT NULL,
 generation bigint NOT NULL,
 device_id text NOT NULL,
 session_hash bytea NOT NULL,
 device_key boolean NOT NULL,
 expires bigint NOT NULL,
 public_key text NOT NULL,
 consumed boolean NOT NULL DEFAULT false,
 approval jsonb,
 PRIMARY KEY(account_id,id)
);
CREATE INDEX IF NOT EXISTS e2ee_fresh_requests_active ON e2ee_fresh_requests(account_id,generation,expires);
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS sas_start jsonb;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS challenge jsonb;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS challenge_session bytea;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS challenge_device_key boolean;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS reveal jsonb;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS answer jsonb;
ALTER TABLE e2ee_fresh_requests ADD COLUMN IF NOT EXISTS confirm jsonb;
CREATE TABLE IF NOT EXISTS server_state (
 singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
 admin_claimed boolean NOT NULL DEFAULT false
);
INSERT INTO server_state(singleton) VALUES(true) ON CONFLICT DO NOTHING;
CREATE TABLE IF NOT EXISTS devices (
 id text PRIMARY KEY,
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 name text NOT NULL,
 access_hash bytea UNIQUE NOT NULL,
 access_expires timestamptz NOT NULL,
 refresh_hash bytea UNIQUE NOT NULL,
 refresh_expires timestamptz NOT NULL,
 expires_at timestamptz NOT NULL,
 last_seen timestamptz NOT NULL DEFAULT now(),
 revoked boolean NOT NULL DEFAULT false
);
CREATE INDEX IF NOT EXISTS devices_account ON devices(account_id);
ALTER TABLE devices ADD COLUMN IF NOT EXISTS web_hash bytea;
ALTER TABLE devices ADD COLUMN IF NOT EXISTS api_hash bytea;
CREATE UNIQUE INDEX IF NOT EXISTS devices_api_key ON devices(api_hash) WHERE api_hash IS NOT NULL;
ALTER TABLE devices ADD COLUMN IF NOT EXISTS sync_epoch text;
ALTER TABLE devices ADD COLUMN IF NOT EXISTS sync_ack bigint NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX IF NOT EXISTS devices_web_session ON devices(web_hash) WHERE web_hash IS NOT NULL;
CREATE TABLE IF NOT EXISTS spent_refresh (
 token_hash bytea PRIMARY KEY,
 device_id text NOT NULL REFERENCES devices(id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS rate_limits (
 key bytea PRIMARY KEY,
 count integer NOT NULL,
 until_at timestamptz NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_accounts (
 account_id text PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
 epoch text NOT NULL,
 cursor_key text NOT NULL,
 revision bigint NOT NULL DEFAULT 0,
 floor bigint NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS sync_entities (
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 id text NOT NULL,
 state jsonb NOT NULL,
 PRIMARY KEY(account_id,id)
);
CREATE TABLE IF NOT EXISTS sync_keys (
 account_id text NOT NULL,
 key text NOT NULL,
 entity_id text NOT NULL,
 PRIMARY KEY(account_id,key),
 FOREIGN KEY(account_id,entity_id) REFERENCES sync_entities(account_id,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS sync_keys_entity ON sync_keys(account_id,entity_id);
ALTER TABLE devices ADD COLUMN IF NOT EXISTS passkey_authenticated_at timestamptz;
CREATE TABLE IF NOT EXISTS passkeys (
 credential_id bytea PRIMARY KEY,
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 rp_id text NOT NULL,
 name text NOT NULL,
 credential jsonb NOT NULL,
 created_at timestamptz NOT NULL DEFAULT now(),
 last_used_at timestamptz
);
CREATE INDEX IF NOT EXISTS passkeys_account ON passkeys(account_id,rp_id);
CREATE TABLE IF NOT EXISTS passkey_app_flows (
 id_hash bytea PRIMARY KEY,
 challenge text NOT NULL,
 device_name text NOT NULL,
 browser_hash bytea,
 account_id text REFERENCES accounts(id) ON DELETE CASCADE,
 credential_id bytea REFERENCES passkeys(credential_id) ON DELETE CASCADE,
 expires_at timestamptz NOT NULL DEFAULT now()+interval '10 minutes'
);
CREATE INDEX IF NOT EXISTS passkey_app_flows_expiry ON passkey_app_flows(expires_at);
ALTER TABLE passkey_app_flows ADD COLUMN IF NOT EXISTS reset_binding jsonb;
ALTER TABLE passkey_app_flows ADD COLUMN IF NOT EXISTS reset_proof_hash bytea;
CREATE INDEX IF NOT EXISTS passkey_app_flows_reset_proof ON passkey_app_flows(reset_proof_hash) WHERE reset_proof_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS passkey_app_flows_reset_owner ON passkey_app_flows((reset_binding->>'account'),(reset_binding->>'device')) WHERE reset_binding IS NOT NULL;
CREATE TABLE IF NOT EXISTS passkey_ceremonies (
 id_hash bytea PRIMARY KEY,
 browser_hash bytea NOT NULL,
 kind text NOT NULL CHECK(kind IN ('register','login')),
 account_id text REFERENCES accounts(id) ON DELETE CASCADE,
 device_id text REFERENCES devices(id) ON DELETE CASCADE,
 flow_hash bytea REFERENCES passkey_app_flows(id_hash) ON DELETE CASCADE,
 name text NOT NULL,
 session_data jsonb NOT NULL,
 expires_at timestamptz NOT NULL DEFAULT now()+interval '5 minutes'
);
CREATE INDEX IF NOT EXISTS passkey_ceremonies_expiry ON passkey_ceremonies(expires_at);

ALTER TABLE sync_accounts ADD COLUMN IF NOT EXISTS library_epoch text NOT NULL DEFAULT '';
CREATE TABLE IF NOT EXISTS sync_library_replacements_glitch (
 account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
 id text NOT NULL,
 device_id text NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
 base_epoch text NOT NULL,
 committed_epoch text NOT NULL DEFAULT '',
 expires_at timestamptz NOT NULL DEFAULT now()+interval '24 hours',
 PRIMARY KEY(account_id,id)
);
CREATE TABLE IF NOT EXISTS sync_library_parts_glitch (
 account_id text NOT NULL,
 replacement_id text NOT NULL,
 part integer NOT NULL,
 payload bytea NOT NULL,
 PRIMARY KEY(account_id,replacement_id,part),
 FOREIGN KEY(account_id,replacement_id) REFERENCES sync_library_replacements_glitch(account_id,id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS sync_entities_revision ON sync_entities(account_id, ((state->>'revision')::bigint));
CREATE TABLE IF NOT EXISTS sync_receipts_v3 (
 device_id text PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
 sequence bigint NOT NULL,
 id text NOT NULL,
 digest bytea NOT NULL,
 receipt bytea NOT NULL
);
CREATE TABLE IF NOT EXISTS traffic_hourly (
 account_id text NOT NULL,
 hour timestamptz NOT NULL,
 device_id text NOT NULL,
 kind text NOT NULL,
 received bigint NOT NULL DEFAULT 0,
 sent bigint NOT NULL DEFAULT 0,
 requests bigint NOT NULL DEFAULT 0,
 PRIMARY KEY(account_id,hour,device_id,kind)
);
DROP TABLE IF EXISTS traffic_daily;

ALTER TABLE sync_accounts ADD COLUMN IF NOT EXISTS library_works bigint NOT NULL DEFAULT 0;
ALTER TABLE sync_accounts ADD COLUMN IF NOT EXISTS synced_chapters bigint NOT NULL DEFAULT 0;
ALTER TABLE sync_accounts ADD COLUMN IF NOT EXISTS read_chapters bigint NOT NULL DEFAULT 0;
ALTER TABLE server_state ADD COLUMN IF NOT EXISTS summary_backfilled_at timestamptz;

CREATE OR REPLACE FUNCTION sync_entity_summary_values(state jsonb)
RETURNS TABLE(library_works int, synced_chapters int, read_chapters int)
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
  SELECT
    ((state->>'deleted'='false' AND state#>>'{entity,kind}'='work'
      AND state#>>'{fields,favorite,value}'='true') IS TRUE)::int,
    ((state->>'deleted'='false' AND state#>>'{entity,kind}'='chapter') IS TRUE)::int,
    ((state->>'deleted'='false' AND state#>>'{entity,kind}'='chapter'
      AND state#>>'{fields,read_state,value,read}'='true') IS TRUE)::int;
$$;

CREATE OR REPLACE FUNCTION sync_entities_summary_after_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  UPDATE sync_accounts s SET
    library_works = library_works + d.lw,
    synced_chapters = synced_chapters + d.sc,
    read_chapters = read_chapters + d.rc
  FROM (
    SELECT account_id,
      sum(v.library_works)::bigint AS lw,
      sum(v.synced_chapters)::bigint AS sc,
      sum(v.read_chapters)::bigint AS rc
    FROM sync_entities_changed_new n, sync_entity_summary_values(n.state) v
    GROUP BY account_id
  ) d WHERE s.account_id = d.account_id AND (d.lw<>0 OR d.sc<>0 OR d.rc<>0);
  RETURN NULL;
END; $$;

CREATE OR REPLACE FUNCTION sync_entities_summary_after_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  UPDATE sync_accounts s SET
    library_works = library_works - d.lw,
    synced_chapters = synced_chapters - d.sc,
    read_chapters = read_chapters - d.rc
  FROM (
    SELECT account_id,
      sum(v.library_works)::bigint AS lw,
      sum(v.synced_chapters)::bigint AS sc,
      sum(v.read_chapters)::bigint AS rc
    FROM sync_entities_changed_old o, sync_entity_summary_values(o.state) v
    GROUP BY account_id
  ) d WHERE s.account_id = d.account_id AND (d.lw<>0 OR d.sc<>0 OR d.rc<>0);
  RETURN NULL;
END; $$;

CREATE OR REPLACE FUNCTION sync_entities_summary_after_update() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  WITH new_sums AS (
    SELECT account_id,
      sum(v.library_works)::bigint AS lw,
      sum(v.synced_chapters)::bigint AS sc,
      sum(v.read_chapters)::bigint AS rc
    FROM sync_entities_changed_new n, sync_entity_summary_values(n.state) v
    GROUP BY account_id
  ), old_sums AS (
    SELECT account_id,
      sum(v.library_works)::bigint AS lw,
      sum(v.synced_chapters)::bigint AS sc,
      sum(v.read_chapters)::bigint AS rc
    FROM sync_entities_changed_old o, sync_entity_summary_values(o.state) v
    GROUP BY account_id
  ), deltas AS (
    SELECT COALESCE(n.account_id, o.account_id) AS account_id,
      COALESCE(n.lw,0) - COALESCE(o.lw,0) AS lw,
      COALESCE(n.sc,0) - COALESCE(o.sc,0) AS sc,
      COALESCE(n.rc,0) - COALESCE(o.rc,0) AS rc
    FROM new_sums n FULL OUTER JOIN old_sums o ON o.account_id = n.account_id
  )
  UPDATE sync_accounts s SET
    library_works = library_works + d.lw,
    synced_chapters = synced_chapters + d.sc,
    read_chapters = read_chapters + d.rc
  FROM deltas d WHERE s.account_id = d.account_id AND (d.lw<>0 OR d.sc<>0 OR d.rc<>0);
  RETURN NULL;
END; $$;

DROP TRIGGER IF EXISTS sync_entities_summary_i ON sync_entities;
CREATE TRIGGER sync_entities_summary_i AFTER INSERT ON sync_entities
REFERENCING NEW TABLE AS sync_entities_changed_new
FOR EACH STATEMENT EXECUTE FUNCTION sync_entities_summary_after_insert();

DROP TRIGGER IF EXISTS sync_entities_summary_d ON sync_entities;
CREATE TRIGGER sync_entities_summary_d AFTER DELETE ON sync_entities
REFERENCING OLD TABLE AS sync_entities_changed_old
FOR EACH STATEMENT EXECUTE FUNCTION sync_entities_summary_after_delete();

DROP TRIGGER IF EXISTS sync_entities_summary_u ON sync_entities;
CREATE TRIGGER sync_entities_summary_u AFTER UPDATE ON sync_entities
REFERENCING OLD TABLE AS sync_entities_changed_old NEW TABLE AS sync_entities_changed_new
FOR EACH STATEMENT EXECUTE FUNCTION sync_entities_summary_after_update();

DO $$
BEGIN
  IF (SELECT summary_backfilled_at FROM server_state) IS NULL THEN
    UPDATE sync_accounts s SET
      library_works   = COALESCE(sub.lw, 0),
      synced_chapters = COALESCE(sub.sc, 0),
      read_chapters   = COALESCE(sub.rc, 0)
    FROM (
      SELECT account_id,
        count(*) FILTER (WHERE state->>'deleted'='false' AND state#>>'{entity,kind}'='work'
          AND state#>>'{fields,favorite,value}'='true') AS lw,
        count(*) FILTER (WHERE state->>'deleted'='false' AND state#>>'{entity,kind}'='chapter') AS sc,
        count(*) FILTER (WHERE state->>'deleted'='false' AND state#>>'{entity,kind}'='chapter'
          AND state#>>'{fields,read_state,value,read}'='true') AS rc
      FROM sync_entities GROUP BY account_id
    ) sub WHERE s.account_id = sub.account_id;
    UPDATE server_state SET summary_backfilled_at = now();
  END IF;
END; $$;
