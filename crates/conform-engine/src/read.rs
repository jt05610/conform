//! Read side: an object as it is now, and the history.
use crate::commands::size_of_event;
use crate::store::StoredObject;
use crate::{Engine, EngineError, MIGRATION_EVENT};
use postgres::Row;

fn stored(r: &Row) -> StoredObject {
    StoredObject {
        id: r.get(0),
        object_type: r.get(1),
        state: r.get(2),
        attributes: r.get(3),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoggedEvent {
    pub uuid: uuid::Uuid,
    pub transition: String,
    pub bindings: std::collections::BTreeMap<String, Vec<String>>,
    pub types: std::collections::BTreeMap<String, String>,
    pub request: serde_json::Value,
    pub time: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Related {
    pub object: StoredObject,
    pub relations: Vec<Link>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub relation: String,
    pub qualifier: String,
    pub outgoing: bool,
    pub object_type: String,
    pub id: String,
}

impl Engine {
    pub fn get_related(
        &mut self,
        object_type: &str,
        id: &str,
    ) -> Result<Option<Related>, EngineError> {
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()?;
        let Some(row) = tx.query_opt(
            "SELECT external_id, l.type, l.state, l.attributes, l.id
             FROM object_latest l JOIN object o ON o.id = l.id WHERE o.type = $1 AND external_id = $2",
            &[&object_type, &id],
        )?
        else {
            return Ok(None);
        };
        let internal: i64 = row.get(4);
        let links = tx.query(
            "SELECT l.qualifier, l.edge_qualifier, l.outgoing, o.type, o.external_id
             FROM (SELECT qualifier, edge_qualifier, true AS outgoing, target_id AS other
                   FROM relation_latest WHERE source_id = $1
                   UNION ALL SELECT qualifier, edge_qualifier, false, source_id
                   FROM relation_latest WHERE target_id = $1) l
             JOIN object o ON o.id = l.other
             ORDER BY l.qualifier, l.outgoing, o.type, o.external_id, l.edge_qualifier",
            &[&internal],
        )?;
        Ok(Some(Related {
            object: stored(&row),
            relations: links
                .iter()
                .map(|r| Link {
                    relation: r.get(0),
                    qualifier: r.get(1),
                    outgoing: r.get(2),
                    object_type: r.get(3),
                    id: r.get(4),
                })
                .collect(),
        }))
    }

    pub fn events(&mut self, since: Option<uuid::Uuid>) -> Result<Vec<LoggedEvent>, EngineError> {
        self.history(since, None, i64::MAX, usize::MAX)
    }

    /// The first `limit` of [`Engine::events`], only those that take the object (type, id) if one is
    /// given, and no more than fit in `bytes` of a `conform.v1.EventsResponse`, but one at least. An event that is still being recorded is never skipped: whoever goes on from the last
    /// one it got sees every event.
    pub fn history(
        &mut self,
        since: Option<uuid::Uuid>,
        object: Option<(&str, &str)>,
        limit: i64,
        bytes: usize,
    ) -> Result<Vec<LoggedEvent>, EngineError> {
        let after: i64 = match since {
            None => 0,
            Some(u) => self
                .client
                .query_opt("SELECT id FROM event WHERE uuid = $1", &[&u])?
                .map(|r| r.get(0))
                .ok_or_else(|| EngineError::BadValue {
                    field: "since".into(),
                    reason: format!("unknown event id {u}"),
                })?,
        };
        let page = self.page(after, i64::MAX, object, limit, bytes)?;
        let last = page.last().map_or(after, |(id, _)| *id);
        // The events of one object are recorded one after the other: each step locks its objects before
        // it takes an event id. Of all events, one with a lower id may be about to be committed. An id
        // that a refused call took looks the same until the firings of this moment are over.
        let whole = object.is_some() || page.len() as i64 == last - after;
        let page = match whole {
            true => page,
            false => {
                crate::store::wait_for_firings(&mut self.client)?;
                self.page(after, last, object, limit, bytes)?
            }
        };
        Ok(page.into_iter().map(|(_, event)| event).collect())
    }

    fn page(
        &mut self,
        after: i64,
        upto: i64,
        object: Option<(&str, &str)>,
        limit: i64,
        bytes: usize,
    ) -> Result<Vec<(i64, LoggedEvent)>, EngineError> {
        let (ty, id) = object.unzip();
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()?;
        let events = tx.bind(
            "SELECT e.id, e.uuid, e.type, to_char(e.time AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    e.attributes->'request',
                    CASE WHEN e.type <> $6 THEN
                      (SELECT jsonb_agg(jsonb_build_array(eo.qualifier, o.type, o.external_id)
                                        ORDER BY eo.qualifier, o.external_id)
                       FROM event_object eo JOIN object o ON o.id = eo.object_id WHERE eo.event_id = e.id)
                    END
             FROM event e WHERE id > $1 AND id <= $2
               AND ($3::text IS NULL OR id IN (
                 SELECT event_id FROM event_object JOIN object x ON x.id = object_id
                 WHERE x.type = $3 AND x.external_id = $4))
             ORDER BY id LIMIT $5",
            &[&after, &upto, &ty, &id, &limit, &MIGRATION_EVENT],
        )?;
        let (mut page, mut size) = (vec![], 0);
        loop {
            // Few at a time: each can be large, and the page may end before the limit.
            let rows = tx.query_portal(&events, 32)?;
            if rows.is_empty() {
                return Ok(page);
            }
            for row in &rows {
                let event = logged(row);
                size += event.size();
                if size > bytes && !page.is_empty() {
                    return Ok(page);
                }
                page.push((row.get(0), event));
            }
        }
    }
}

impl LoggedEvent {
    fn size(&self) -> usize {
        let objects = self.bindings.iter().map(|(arc, ids)| {
            let names = arc.len() + self.types[arc].len();
            (names, ids.len(), ids.iter().map(String::len).sum())
        });
        size_of_event(&self.transition, &self.request, objects)
    }
}

fn logged(r: &Row) -> LoggedEvent {
    let objects: Option<serde_json::Value> = r.get(5);
    let objects: Vec<[String; 3]> = objects
        .map(|o| serde_json::from_value(o).expect("the query's own shape"))
        .unwrap_or_default();
    let mut event = LoggedEvent {
        uuid: r.get(1),
        transition: r.get(2),
        time: r.get(3),
        request: r.get::<_, Option<_>>(4).unwrap_or_default(),
        bindings: Default::default(),
        types: Default::default(),
    };
    for [arc, ty, id] in objects {
        event.bindings.entry(arc.clone()).or_default().push(id);
        event.types.insert(arc, ty);
    }
    event
}
