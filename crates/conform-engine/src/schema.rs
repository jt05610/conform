use crate::{Engine, EngineError};

const SCHEMA_VERSION: i32 = 2;

const DDL: &str = "
CREATE TABLE model (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  hash text NOT NULL,
  verification jsonb,
  -- The sources the hash is over, so a past model version can be rebuilt (replay, migrations).
  descriptor_set bytea NOT NULL,
  cel_json bytea NOT NULL
);
CREATE UNIQUE INDEX model_hash_verified ON model (hash, (verification IS NOT NULL));
CREATE TABLE event (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  uuid uuid NOT NULL UNIQUE,
  model_id bigint NOT NULL REFERENCES model(id),
  type text NOT NULL,
  -- The OCEL event time (the caller's `occurred_at`); `inserted_at` is the engine's own clock.
  time timestamptz NOT NULL,
  inserted_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  attributes jsonb NOT NULL
);
-- The log's current model: one row at most, maintained by the engine (see the invariant in `store.rs`: it moves only with an event).
CREATE TABLE log_head (
  only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
  model_id bigint NOT NULL REFERENCES model(id)
);
CREATE SEQUENCE object_id_seq;
-- `external_id` is the caller-facing id, unique per type; `id` stays internal.
CREATE TABLE object (
  id bigint PRIMARY KEY,
  type text NOT NULL,
  external_id text NOT NULL
);
CREATE UNIQUE INDEX object_type_external_id ON object (type, external_id);
CREATE TABLE event_object (
  event_id bigint NOT NULL REFERENCES event(id),
  object_id bigint NOT NULL REFERENCES object(id),
  qualifier text NOT NULL,
  PRIMARY KEY (event_id, object_id, qualifier)
);
-- Serves the history of one object.
CREATE INDEX event_object_object ON event_object (object_id, event_id);
-- One row per object an event changed: the state it put the object in, and that state's deadline
-- (`leave_by`), null when it has none. The attribute values the event assigned are in
-- `object_value`; each fact is stored once.
CREATE TABLE object_change (
  event_id bigint NOT NULL REFERENCES event(id),
  object_id bigint NOT NULL REFERENCES object(id),
  state text NOT NULL,
  leave_by timestamptz,
  PRIMARY KEY (object_id, event_id)
);
-- The attribute values each change assigned, one row per attribute (OCEL 2.0's object change table): an object's
-- creation assigns every attribute it has, a later change only those whose value changed. `value` is NULL when the
-- change removed the attribute. An object's current value of an attribute is its row with the highest `event_id`
-- (the engine's commit order, not the caller's event time): one backward probe of the primary key.
CREATE TABLE object_value (
  object_id bigint NOT NULL,
  attribute text NOT NULL,
  event_id bigint NOT NULL,
  value jsonb,
  PRIMARY KEY (object_id, attribute, event_id),
  FOREIGN KEY (object_id, event_id) REFERENCES object_change (object_id, event_id)
);
CREATE TABLE object_object (
  event_id bigint NOT NULL REFERENCES event(id),
  source_id bigint NOT NULL REFERENCES object(id),
  target_id bigint NOT NULL REFERENCES object(id),
  qualifier text NOT NULL,
  -- the name of the target in the token (`oven`); `qualifier` above is the place (`Baking`).
  edge_qualifier text NOT NULL,
  op text NOT NULL CHECK (op IN ('link', 'unlink')),
  PRIMARY KEY (source_id, target_id, qualifier, edge_qualifier, event_id)
);
CREATE INDEX object_object_target ON object_object (target_id);
-- The messages an event emitted.
CREATE TABLE event_emitted (
  event_id bigint NOT NULL REFERENCES event(id),
  message text NOT NULL,
  payload jsonb NOT NULL,
  PRIMARY KEY (event_id, message)
);
-- The inbox: a message waits here, once for each channel that takes it, until a receiver fires.
CREATE TABLE incoming (
  -- `receive` takes messages by event, then by `id`: the order in which the steps were recorded, and within a step
  -- the order in which it sent them. A clock can go back.
  id bigint GENERATED ALWAYS AS IDENTITY,
  event_id bigint NOT NULL REFERENCES event(id),
  -- The uuid of the event that emitted the message.
  source uuid NOT NULL REFERENCES event(uuid),
  message text NOT NULL,
  channel text NOT NULL,
  payload jsonb NOT NULL,
  queued_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  -- The deadline of the message in its channel; null when it has none or has been tried after it.
  due_at timestamptz,
  PRIMARY KEY (source, message, channel)
);
CREATE INDEX incoming_due ON incoming (due_at) WHERE due_at IS NOT NULL;
CREATE UNIQUE INDEX incoming_queue ON incoming (event_id, id);
-- The permanent record of the message consumed by a firing.
CREATE TABLE received (
  event uuid PRIMARY KEY REFERENCES event(uuid),
  source uuid NOT NULL REFERENCES event(uuid),
  message text NOT NULL,
  channel text NOT NULL,
  UNIQUE (source, message, channel)
);
-- The nets that have a service. It is written here, and not only known to a server, so that every server on this
-- database writes the calls, whatever it was started with.
CREATE TABLE service (
  package text PRIMARY KEY,
  -- The last event before it was written: later steps have calls.
  after_event bigint NOT NULL,
  -- How many steps of the net there were by then; null until they are counted.
  unsent bigint
);
-- The calls to make: one for each step and each service that hears of it, until that service answers OK. The request is in
-- the bytes of the model that took the step, so a later model does not matter.
CREATE TABLE call (
  event_id bigint NOT NULL REFERENCES event(id),
  package text NOT NULL,
  -- `<package>.<Service>/<rpc>`.
  rpc text NOT NULL,
  request bytea NOT NULL,
  -- The ids that the engine made, by the response field that names them.
  made jsonb NOT NULL,
  attempts int NOT NULL DEFAULT 0,
  due_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  -- Why the last attempt failed.
  error text,
  PRIMARY KEY (event_id, package)
);
-- Calls are made in the order in which they are due, so that those that fail do not keep a new one waiting.
CREATE INDEX call_due ON call (package, due_at, event_id);
-- The objects of each call: it waits for the earlier calls about them to the same service.
CREATE TABLE call_object (
  event_id bigint NOT NULL,
  package text NOT NULL,
  object_id bigint NOT NULL REFERENCES object(id),
  PRIMARY KEY (event_id, package, object_id),
  FOREIGN KEY (event_id, package) REFERENCES call (event_id, package) ON DELETE CASCADE
);
CREATE INDEX call_object_queue ON call_object (package, object_id, event_id);
CREATE TABLE timers (
  object_id bigint PRIMARY KEY REFERENCES object(id),
  change_event_id bigint NOT NULL REFERENCES event(id),
  leave_by timestamptz NOT NULL,
  due_at timestamptz NOT NULL
) WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.01, autovacuum_analyze_scale_factor = 0.01);
CREATE INDEX timers_due ON timers (due_at, object_id);
CREATE TABLE expired (
  event uuid PRIMARY KEY REFERENCES event(uuid),
  object_id bigint NOT NULL REFERENCES object(id),
  change_event_id bigint NOT NULL REFERENCES event(id),
  leave_by timestamptz NOT NULL,
  UNIQUE (object_id, change_event_id)
);
-- An object's attributes as of event `upto` (inclusive): the newest value of each attribute it was assigned, skipping
-- removed ones. Walks the object's distinct attributes through the primary key and probes each once, so the cost is
-- per attribute, never per row of history.
CREATE FUNCTION object_attributes_at(o_id bigint, upto bigint) RETURNS jsonb LANGUAGE sql STABLE AS $$
  WITH RECURSIVE attrs(attribute) AS (
    (SELECT attribute FROM object_value WHERE object_id = o_id ORDER BY attribute LIMIT 1)
    UNION ALL
    SELECT (SELECT v.attribute FROM object_value v
            WHERE v.object_id = o_id AND v.attribute > attrs.attribute ORDER BY v.attribute LIMIT 1)
    FROM attrs WHERE attrs.attribute IS NOT NULL)
  SELECT coalesce(jsonb_object_agg(attrs.attribute, v.value) FILTER (WHERE v.value IS NOT NULL), '{}')
  FROM attrs
  CROSS JOIN LATERAL (
    SELECT value FROM object_value
    WHERE object_id = o_id AND attribute = attrs.attribute AND event_id <= upto
    ORDER BY event_id DESC LIMIT 1) v
  WHERE attrs.attribute IS NOT NULL
$$;
-- Internal ids, for the engine's own queries. Each object's newest change, found by one probe of its key.
CREATE VIEW object_latest AS
  SELECT o.id, o.type, c.state, object_attributes_at(o.id, c.event_id) AS attributes, c.event_id, c.leave_by
  FROM object o
  CROSS JOIN LATERAL (
    SELECT state, event_id, leave_by FROM object_change WHERE object_id = o.id ORDER BY event_id DESC LIMIT 1) c;
CREATE VIEW relation_latest AS
  SELECT source_id, target_id, qualifier, edge_qualifier FROM (
    SELECT DISTINCT ON (source_id, target_id, qualifier, edge_qualifier) source_id, target_id, qualifier, edge_qualifier, op
    FROM object_object ORDER BY source_id, target_id, qualifier, edge_qualifier, event_id DESC) latest
  WHERE op = 'link';
-- Pin the function to its own schema, not the caller's or the migrator's full path.
-- pg_temp goes last so temporary relations cannot shadow this schema's tables.
DO $$ BEGIN
  EXECUTE format('ALTER FUNCTION object_attributes_at(bigint, bigint) SET search_path TO pg_catalog, %I, pg_temp', current_schema());
END $$;
-- External ids: what callers and readers see.
CREATE VIEW object_current AS
  SELECT o.external_id AS id, l.type, l.state, l.attributes, l.event_id
  FROM object_latest l JOIN object o ON o.id = l.id;
CREATE VIEW relation_current AS
  SELECT s.external_id AS source_id, s.type AS source_type, t.external_id AS target_id, t.type AS target_type,
         l.qualifier, l.edge_qualifier
  FROM relation_latest l JOIN object s ON s.id = l.source_id JOIN object t ON t.id = l.target_id;
CREATE FUNCTION conform_reject_mutation() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
  RAISE EXCEPTION 'append-only: % on % is not allowed', TG_OP, TG_TABLE_NAME USING ERRCODE = 'restrict_violation';
END $$;
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON event FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON object FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON event_object FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON object_change FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON object_value FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON object_object FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON event_emitted FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON received FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON expired FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
CREATE TRIGGER conform_append_only BEFORE UPDATE OR DELETE ON model FOR EACH ROW EXECUTE FUNCTION conform_reject_mutation();
";

fn is_created(c: &mut impl postgres::GenericClient) -> Result<bool, EngineError> {
    if !c
        .query_one("SELECT to_regclass('schema_version') IS NOT NULL", &[])?
        .get::<_, bool>(0)
    {
        return Ok(false);
    }
    match c.query_opt("SELECT version FROM schema_version", &[])? {
        None => Ok(false),
        Some(r) if r.get::<_, i32>(0) == SCHEMA_VERSION => Ok(true),
        Some(r) => Err(EngineError::Unsupported(format!(
            "the database was made by another version of Conform: its schema version is {}, and this one needs {SCHEMA_VERSION}",
            r.get::<_, i32>(0)
        ))),
    }
}

impl Engine {
    /// Creates the OCEL tables and views in the connection's current schema, once. When they are there
    /// this takes no table locks, so it cannot deadlock with a firing. Two engines that find them missing
    /// take turns on an advisory lock. A database with another schema version is refused, unchanged.
    pub fn migrate(&mut self) -> Result<(), EngineError> {
        if is_created(&mut self.client)? {
            return Ok(());
        }
        let mut tx = self.client.transaction()?;
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended('conform.schema:' || current_schema(), 0))",
            &[],
        )?;
        // The other engine may have finished while this one waited for the lock.
        if !is_created(&mut tx)? {
            tx.batch_execute("CREATE TABLE IF NOT EXISTS schema_version (only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row), version int NOT NULL)")?;
            tx.batch_execute(DDL)?;
            tx.execute(
                "INSERT INTO schema_version (version) VALUES ($1)",
                &[&SCHEMA_VERSION],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
