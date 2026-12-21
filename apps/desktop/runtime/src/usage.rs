use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use rusqlite::{
    params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension,
    Row,
};
use rusqlite_migration::{Migrations, M};

use desktop_core::{
    contracts::{RequestActivity, ResponseInterruption, UsageSummary},
    private_fs::{self, Publish},
    usage::{UsageModelPoint, UsagePage, UsagePoint, UsageQuery},
};

const DEFAULT_PAGE_SIZE: usize = 20;
const MAX_PAGE_SIZE: usize = 100;

pub struct UsageStore {
    connection: Mutex<Connection>,
    reader: Option<Mutex<Connection>>,
}

pub(crate) struct UsageChange {
    previous: Option<RequestActivity>,
    pub current: RequestActivity,
}

impl UsageChange {
    /// Keep these contributions in sync with the full SQL summary used on resume.
    pub fn apply(&self, session: &str, totals: &mut UsageSummary) {
        if let Some(old) = self
            .previous
            .as_ref()
            .filter(|row| row.session_id == session)
        {
            adjust(totals, old, u64::saturating_sub, -1.0);
        }
        if self.current.session_id == session {
            adjust(totals, &self.current, u64::saturating_add, 1.0);
        }
    }
}

fn adjust(total: &mut UsageSummary, row: &RequestActivity, change: fn(u64, u64) -> u64, sign: f64) {
    total.requests = change(total.requests, 1);
    total.input_tokens = change(total.input_tokens, row.input_tokens.unwrap_or_default());
    total.output_tokens = change(total.output_tokens, row.output_tokens.unwrap_or_default());
    total.cache_read_tokens = change(
        total.cache_read_tokens,
        row.cache_read_tokens.unwrap_or_default(),
    );
    total.cache_write_tokens = change(
        total.cache_write_tokens,
        row.cache_write_tokens.unwrap_or_default(),
    );
    total.image_count = change(total.image_count, row.image_count.unwrap_or_default());
    total.audio_seconds = change(total.audio_seconds, row.audio_seconds.unwrap_or_default());
    total.speech_characters = change(
        total.speech_characters,
        row.speech_characters.unwrap_or_default(),
    );
    total.protected = change(
        total.protected,
        u64::from(row.verified == Some(true) && (200..300).contains(&row.status)),
    );
    total.blocked_locally = change(total.blocked_locally, u64::from(!row.left_device));
    total.failed_proof = change(total.failed_proof, u64::from(row.verified == Some(false)));
    total.cost_usd += sign * row.cost_usd.unwrap_or_default();
}

impl UsageStore {
    pub fn active_session(&self) -> Result<Option<(String, u64)>, String> {
        self.lock()?
            .query_row(
                "SELECT session_id, started_at FROM active_session WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| format!("Cannot read the current session: {error}"))
    }

    pub fn save_active_session(&self, id: &str, started_at: u64) -> Result<(), String> {
        self.lock()?.execute(
            "INSERT INTO active_session (singleton, session_id, started_at) VALUES (1, ?1, ?2)
             ON CONFLICT(singleton) DO UPDATE SET session_id = excluded.session_id, started_at = excluded.started_at",
            params![id, started_at],
        ).map(|_| ()).map_err(|error| format!("Cannot save the current session: {error}"))
    }

    pub fn end_session(&self) -> Result<(), String> {
        self.lock()?
            .execute("DELETE FROM active_session WHERE singleton = 1", [])
            .map(|_| ())
            .map_err(|error| format!("Cannot end the current session: {error}"))
    }
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let parent = path
            .parent()
            .ok_or("The usage database path has no parent")?;
        private_fs::create_private_dir(parent)
            .map_err(|error| format!("Cannot create the app data directory: {error}"))?;
        // SQLite NOFOLLOW rejects symlinks in *any* component, including
        // macOS /var. Resolve the directory only, never the database itself.
        #[cfg(unix)]
        let path = parent
            .join(".")
            .canonicalize()
            .map_err(|error| format!("Cannot resolve the app data directory: {error}"))?
            .join(path.file_name().ok_or("Missing usage database filename")?);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err("Refusing to open a symlink as the usage database".to_string());
            }
            Ok(_) => secure_file(&path)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                private_fs::write_private(&path, "")
                    .map_err(|error| format!("Cannot create the usage database: {error}"))?;
            }
            Err(error) => return Err(format!("Cannot inspect the usage database: {error}")),
        }
        let mut store = Self::new(
            Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|error| format!("Cannot open the usage database: {error}"))?,
        )?;
        secure_file(&path)?;
        // WAL readers can hold a consistent snapshot without blocking the writer.
        // Fall back to the writer for an in-memory store or unavailable reader.
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        store.reader = match Connection::open_with_flags(&path, flags) {
            Ok(reader) => Some(Mutex::new(reader)),
            Err(error) => {
                tracing::warn!("Using one usage connection: {error}");
                None
            }
        };
        Ok(store)
    }

    pub fn memory() -> Result<Self, String> {
        Self::new(
            Connection::open_in_memory()
                .map_err(|error| format!("Cannot open the fallback usage database: {error}"))?,
        )
    }

    /// Brings the schema up to date; see [`MIGRATIONS`].
    fn new(mut connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;",
            )
            .map_err(|error| format!("Cannot initialize the usage database: {error}"))?;
        MIGRATIONS
            .to_latest(&mut connection)
            .map_err(|error| format!("Cannot upgrade the usage database: {error}"))?;
        Ok(Self {
            connection: Mutex::new(connection),
            reader: None,
        })
    }

    /// The persisted row is also the source of truth for the live preview.
    /// Read its prior contribution by primary key, even after it left the preview.
    pub(crate) fn record(
        &self,
        items: &[(RequestActivity, Option<String>)],
    ) -> Result<Vec<UsageChange>, String> {
        let mut connection = self.lock()?;
        let tx = connection.transaction().map_err(db_error)?;
        let mut changes = Vec::with_capacity(items.len());
        {
            let mut lookup = tx
                .prepare_cached(&format!("SELECT {COLUMNS} FROM usage_records WHERE id = ?"))
                .map_err(db_error)?;
            let mut write = tx.prepare_cached(&format!(
                "INSERT INTO usage_records (
                   id, session_id, at, agent, model, method, path, status, streamed,
                   receipt_id, verified, detail, locally_constrained, rewritten,
                   left_device, input_tokens, output_tokens, cache_read_tokens,
                   cache_write_tokens, cost_usd, response_interruption, image_count,
                   audio_seconds, speech_characters, receipt, updated_at
                 ) VALUES (
                   ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                   ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, unixepoch()
                 )
                 ON CONFLICT(id) DO UPDATE SET
                   session_id = excluded.session_id,
                   at = min(usage_records.at, excluded.at),
                   agent = coalesce(excluded.agent, usage_records.agent),
                   model = coalesce(excluded.model, usage_records.model),
                   method = excluded.method,
                   path = excluded.path,
                   status = CASE WHEN usage_records.status = 0 OR usage_records.status BETWEEN 200 AND 299 THEN excluded.status ELSE usage_records.status END,
                   streamed = max(usage_records.streamed, excluded.streamed),
                   receipt_id = coalesce(excluded.receipt_id, usage_records.receipt_id),
                   verified = coalesce(excluded.verified, usage_records.verified),
                   detail = CASE WHEN (usage_records.status != 0 AND usage_records.status NOT BETWEEN 200 AND 299 AND usage_records.detail != '') OR excluded.detail = '' THEN usage_records.detail ELSE excluded.detail END,
                   locally_constrained = coalesce(excluded.locally_constrained, usage_records.locally_constrained),
                   rewritten = coalesce(excluded.rewritten, usage_records.rewritten),
                   left_device = max(usage_records.left_device, excluded.left_device),
                   input_tokens = coalesce(excluded.input_tokens, usage_records.input_tokens),
                   output_tokens = coalesce(excluded.output_tokens, usage_records.output_tokens),
                   cache_read_tokens = coalesce(excluded.cache_read_tokens, usage_records.cache_read_tokens),
                   cache_write_tokens = coalesce(excluded.cache_write_tokens, usage_records.cache_write_tokens),
                   cost_usd = coalesce(excluded.cost_usd, usage_records.cost_usd),
                   response_interruption = nullif(max(coalesce(usage_records.response_interruption, 0), coalesce(excluded.response_interruption, 0)), 0),
                   image_count = coalesce(excluded.image_count, usage_records.image_count),
                   audio_seconds = coalesce(excluded.audio_seconds, usage_records.audio_seconds),
                   speech_characters = coalesce(excluded.speech_characters, usage_records.speech_characters),
                   receipt = coalesce(excluded.receipt, usage_records.receipt),
                   updated_at = unixepoch()
                 RETURNING {COLUMNS}"
            )).map_err(db_error)?;
            for (item, receipt) in items {
                if item.path == "/v1/models" {
                    continue;
                }
                let previous = lookup
                    .query_row([&item.id], row_to_activity)
                    .optional()
                    .map_err(db_error)?;
                let current = write
                    .query_row(
                        params![
                            item.id,
                            item.session_id,
                            item.at,
                            item.agent,
                            item.model,
                            item.method,
                            item.path,
                            item.status,
                            item.streamed,
                            item.receipt_id,
                            item.verified,
                            item.detail,
                            item.local_policy_applied,
                            item.rewritten,
                            item.left_device,
                            item.input_tokens,
                            item.output_tokens,
                            item.cache_read_tokens,
                            item.cache_write_tokens,
                            item.cost_usd,
                            item.response_interruption.map(|cause| cause as u8),
                            item.image_count,
                            item.audio_seconds,
                            item.speech_characters,
                            receipt,
                        ],
                        row_to_activity,
                    )
                    .map_err(|error| format!("Cannot save usage: {error}"))?;
                changes.push(UsageChange { previous, current });
            }
        }
        tx.commit().map_err(db_error)?;
        Ok(changes)
    }

    #[cfg(test)]
    fn upsert(&self, item: &RequestActivity) -> Result<(), String> {
        self.record(&[(item.clone(), None)]).map(|_| ())
    }

    pub fn page(&self, query: &UsageQuery) -> Result<UsagePage, String> {
        let (where_sql, bindings) = filters(query, true)?;
        let (summary_where, summary_bindings) = filters(query, false)?;
        let limit = query
            .limit
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let mut reader = self.reader()?;
        let connection = reader.transaction().map_err(db_error)?;
        let mut item_bindings = bindings;
        item_bindings.push(SqlValue::Integer((limit + 1) as i64));
        let mut items = query_all(
            &connection,
            &format!(
                "SELECT {COLUMNS} FROM usage_records {where_sql} ORDER BY at DESC, id DESC LIMIT ?"
            ),
            &item_bindings,
            row_to_activity,
        )?;
        let has_more = items.len() > limit;
        items.truncate(limit);
        let next_cursor = has_more
            .then(|| items.last().map(|item| format!("{}:{}", item.at, item.id)))
            .flatten();

        let summary = summary(&connection, &summary_where, &summary_bindings)?;
        let series = series(&connection, &summary_where, &summary_bindings)?;
        let model_series = model_series(&connection, &summary_where, &summary_bindings)?;
        let agents = facet(&connection, "agent")?;
        let models = facet(&connection, "model")?;
        connection.commit().map_err(db_error)?;
        Ok(UsagePage {
            items,
            next_cursor,
            summary,
            series,
            model_series,
            agents,
            models,
        })
    }

    pub fn session_summary(&self, session_id: &str) -> Result<UsageSummary, String> {
        let query = UsageQuery {
            session_id: Some(session_id.to_string()),
            ..UsageQuery::default()
        };
        let (where_sql, bindings) = filters(&query, false)?;
        let connection = self.lock()?;
        summary(&connection, &where_sql, &bindings)
    }

    pub fn get(&self, record_id: &str) -> Result<Option<RequestActivity>, String> {
        let record_id = clean_filter(Some(record_id), "record")?
            .ok_or_else(|| "Invalid usage record".to_string())?;
        self.lock()?
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM usage_records WHERE id = ? AND path != '/v1/models'"
                ),
                [record_id],
                row_to_activity,
            )
            .optional()
            .map_err(db_error)
    }

    /// A record's saved receipt document (`Some(None)` when its audit fetched
    /// none); `None` when there is no such record.
    pub fn receipt(&self, record_id: &str) -> Result<Option<Option<String>>, String> {
        let record_id = clean_filter(Some(record_id), "record")?
            .ok_or_else(|| "Invalid usage record".to_string())?;
        self.lock()?
            .query_row(
                "SELECT receipt FROM usage_records WHERE id = ? AND path != '/v1/models'",
                [record_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)
    }

    pub fn export_csv(&self, query: &UsageQuery, path: &Path) -> Result<usize, String> {
        if path.as_os_str().is_empty() {
            return Err("Choose a destination for the CSV export".to_string());
        }
        let (where_sql, bindings) = filters(query, false)?;
        let mut count = 0;
        private_fs::publish(path, Publish::NoClobber, |file| {
            let mut csv = csv::Writer::from_writer(file);
            csv.write_record([
                "timestamp",
                "id",
                "session_id",
                "agent",
                "model",
                "method",
                "path",
                "status",
                "streamed",
                "left_device",
                "receipt_id",
                "verified",
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_write_tokens",
                "cost_usd",
                "detail",
                "image_count",
                "audio_seconds",
                "speech_characters",
            ])?;

            {
                let connection = self.reader().map_err(io::Error::other)?;
                let mut statement = connection
                    .prepare(&format!(
                        "SELECT {COLUMNS} FROM usage_records {where_sql} ORDER BY at DESC, id DESC"
                    ))
                    .map_err(io::Error::other)?;
                let rows = statement
                    .query_map(params_from_iter(bindings.iter()), row_to_activity)
                    .map_err(io::Error::other)?;
                for item in rows {
                    csv.write_record(csv_record(&item.map_err(io::Error::other)?))?;
                    count += 1;
                }
            }
            csv.flush()
        })
        .map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists | ErrorKind::NotFound | ErrorKind::PermissionDenied => {
                "Cannot create the usage export. Choose a new writable file path.".to_string()
            }
            _ => "The usage export could not be completed.".to_string(),
        })?;
        Ok(count)
    }

    pub fn clear(&self) -> Result<u64, String> {
        let changed = self
            .lock()?
            .execute("DELETE FROM usage_records", [])
            .map_err(db_error)?;
        Ok(changed as u64)
    }

    fn reader(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.reader
            .as_ref()
            .unwrap_or(&self.connection)
            .lock()
            .map_err(|_| "The usage database is unavailable".to_string())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "The usage database is unavailable".to_string())
    }
}

fn csv_record(item: &RequestActivity) -> [String; 21] {
    [
        item.at.to_string(),
        item.id.clone(),
        item.session_id.clone(),
        item.agent.clone().unwrap_or_default(),
        item.model.clone().unwrap_or_default(),
        item.method.clone(),
        item.path.clone(),
        item.status.to_string(),
        item.streamed.to_string(),
        item.left_device.to_string(),
        item.receipt_id.clone().unwrap_or_default(),
        item.verified
            .map(|value| value.to_string())
            .unwrap_or_default(),
        optional_number(item.input_tokens),
        optional_number(item.output_tokens),
        optional_number(item.cache_read_tokens),
        optional_number(item.cache_write_tokens),
        item.cost_usd
            .map(|value| value.to_string())
            .unwrap_or_default(),
        item.detail.clone(),
        optional_number(item.image_count),
        optional_number(item.audio_seconds),
        optional_number(item.speech_characters),
    ]
    .map(neutralize_formula)
}

/// The usage schema, versioned by `PRAGMA user_version`. Version 1 is the 0.1
/// schema: 0.1 databases (version 0) already have its tables, which its
/// `IF NOT EXISTS` lets them adopt. Append migrations; never edit one.
const SCHEMA_V1: &str = "CREATE TABLE IF NOT EXISTS active_session (
       singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
       session_id TEXT NOT NULL,
       started_at INTEGER NOT NULL
     );
     CREATE TABLE IF NOT EXISTS usage_records (
       id TEXT PRIMARY KEY NOT NULL,
       session_id TEXT NOT NULL,
       at INTEGER NOT NULL,
       agent TEXT,
       model TEXT,
       method TEXT NOT NULL,
       path TEXT NOT NULL,
       status INTEGER NOT NULL,
       streamed INTEGER NOT NULL,
       receipt_id TEXT,
       verified INTEGER,
       detail TEXT NOT NULL,
       locally_constrained INTEGER,
       rewritten INTEGER,
       left_device INTEGER NOT NULL,
       input_tokens INTEGER,
       output_tokens INTEGER,
       cache_read_tokens INTEGER,
       cache_write_tokens INTEGER,
       cost_usd REAL,
       updated_at INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS usage_records_at ON usage_records(at DESC, id DESC);
     CREATE INDEX IF NOT EXISTS usage_records_agent ON usage_records(agent, at DESC);
     CREATE INDEX IF NOT EXISTS usage_records_model ON usage_records(model, at DESC);
     CREATE INDEX IF NOT EXISTS usage_records_session ON usage_records(session_id, at DESC);";

const MIGRATIONS_SLICE: &[M<'_>] = &[
    M::up(SCHEMA_V1),
    // The receipt document as the service returned it (spec §7.2).
    M::up("ALTER TABLE usage_records ADD COLUMN receipt TEXT;"),
    M::up("ALTER TABLE usage_records ADD COLUMN response_interruption INTEGER CHECK (response_interruption IN (1, 2));"),
    // Billed media a response reported; rows from earlier releases stay NULL.
    M::up(
        "ALTER TABLE usage_records ADD COLUMN image_count INTEGER;
         ALTER TABLE usage_records ADD COLUMN audio_seconds INTEGER;",
    ),
    M::up("ALTER TABLE usage_records ADD COLUMN speech_characters INTEGER;"),
];
const MIGRATIONS: Migrations<'_> = Migrations::from_slice(MIGRATIONS_SLICE);

fn filters(query: &UsageQuery, include_cursor: bool) -> Result<(String, Vec<SqlValue>), String> {
    let mut clauses = vec!["path != '/v1/models'".to_string()];
    let mut values = Vec::new();
    if let Some(agent) = clean_filter(query.agent.as_deref(), "agent")? {
        clauses.push("agent = ?".to_string());
        values.push(SqlValue::Text(agent));
    }
    if let Some(model) = clean_filter(query.model.as_deref(), "model")? {
        clauses.push("model = ?".to_string());
        values.push(SqlValue::Text(model));
    }
    if let Some(session_id) = clean_filter(query.session_id.as_deref(), "session")? {
        clauses.push("session_id = ?".to_string());
        values.push(SqlValue::Text(session_id));
    }
    if let Some(since) = query.since {
        clauses.push("at >= ?".to_string());
        values.push(SqlValue::Integer(to_i64(since)?));
    }
    if let Some(until) = query.until {
        clauses.push("at < ?".to_string());
        values.push(SqlValue::Integer(to_i64(until)?));
    }
    if include_cursor {
        if let Some(cursor) = query.cursor.as_deref() {
            let (at, id) = parse_cursor(cursor)?;
            clauses.push("(at < ? OR (at = ? AND id < ?))".to_string());
            values.push(SqlValue::Integer(to_i64(at)?));
            values.push(SqlValue::Integer(to_i64(at)?));
            values.push(SqlValue::Text(id));
        }
    }
    Ok((format!("WHERE {}", clauses.join(" AND ")), values))
}

fn clean_filter(value: Option<&str>, name: &str) -> Result<Option<String>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.len() > 200 || value.chars().any(char::is_control) {
        return Err(format!("Invalid usage {name} filter"));
    }
    Ok(Some(value.to_string()))
}

fn parse_cursor(value: &str) -> Result<(u64, String), String> {
    let (at, id) = value
        .split_once(':')
        .ok_or_else(|| "Invalid usage cursor".to_string())?;
    let at = at
        .parse::<u64>()
        .map_err(|_| "Invalid usage cursor".to_string())?;
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err("Invalid usage cursor".to_string());
    }
    Ok((at, id.to_string()))
}

fn summary(
    connection: &Connection,
    where_sql: &str,
    bindings: &[SqlValue],
) -> Result<UsageSummary, String> {
    connection
        .query_row(
            &format!(
                "SELECT count(*), coalesce(sum(input_tokens), 0), coalesce(sum(output_tokens), 0),
                        coalesce(sum(cache_read_tokens), 0), coalesce(sum(cache_write_tokens), 0),
                        coalesce(sum(cost_usd), 0),
                        coalesce(sum(image_count), 0), coalesce(sum(audio_seconds), 0),
                        coalesce(sum(speech_characters), 0),
                        coalesce(sum(CASE WHEN verified = 1 AND status BETWEEN 200 AND 299 THEN 1 ELSE 0 END), 0),
                        coalesce(sum(CASE WHEN left_device = 0 THEN 1 ELSE 0 END), 0),
                        coalesce(sum(CASE WHEN verified = 0 THEN 1 ELSE 0 END), 0)
                 FROM usage_records {where_sql}"
            ),
            params_from_iter(bindings.iter()),
            |row| {
                Ok(UsageSummary {
                    requests: row.get(0)?,
                    input_tokens: row.get(1)?,
                    output_tokens: row.get(2)?,
                    cache_read_tokens: row.get(3)?,
                    cache_write_tokens: row.get(4)?,
                    cost_usd: row.get(5)?,
                    image_count: row.get(6)?,
                    audio_seconds: row.get(7)?,
                    speech_characters: row.get(8)?,
                    protected: row.get(9)?,
                    blocked_locally: row.get(10)?,
                    failed_proof: row.get(11)?,
                })
            },
        )
        .map_err(db_error)
}

fn series(
    connection: &Connection,
    where_sql: &str,
    bindings: &[SqlValue],
) -> Result<Vec<UsagePoint>, String> {
    query_all(
        connection,
        &format!(
            "SELECT strftime('%Y-%m-%d', at, 'unixepoch', 'localtime') AS day, count(*),
                    coalesce(sum(input_tokens), 0),
                    coalesce(sum(output_tokens), 0),
                    coalesce(sum(coalesce(input_tokens, 0) + coalesce(output_tokens, 0)), 0),
                    coalesce(sum(cost_usd), 0)
             FROM usage_records {where_sql} GROUP BY day ORDER BY day ASC"
        ),
        bindings,
        |row| {
            Ok(UsagePoint {
                day: row.get(0)?,
                requests: row.get(1)?,
                input_tokens: row.get(2)?,
                output_tokens: row.get(3)?,
                tokens: row.get(4)?,
                cost_usd: row.get(5)?,
            })
        },
    )
}

fn model_series(
    connection: &Connection,
    where_sql: &str,
    bindings: &[SqlValue],
) -> Result<Vec<UsageModelPoint>, String> {
    query_all(
        connection,
        &format!(
            "SELECT strftime('%Y-%m-%d', at, 'unixepoch', 'localtime') AS day, model,
                count(*), coalesce(sum(coalesce(input_tokens, 0) + coalesce(output_tokens, 0)), 0),
                coalesce(sum(cost_usd), 0)
         FROM usage_records {where_sql} GROUP BY day, model ORDER BY day, model"
        ),
        bindings,
        |row| {
            Ok(UsageModelPoint {
                day: row.get(0)?,
                model: row.get(1)?,
                requests: row.get(2)?,
                tokens: row.get(3)?,
                cost_usd: row.get(4)?,
            })
        },
    )
}

fn facet(connection: &Connection, column: &str) -> Result<Vec<String>, String> {
    query_all(
        connection,
        &format!(
            "SELECT DISTINCT {column} FROM usage_records \
             WHERE path != '/v1/models' AND {column} IS NOT NULL AND {column} != '' \
             ORDER BY {column}"
        ),
        &[],
        |row| row.get(0),
    )
}

/// Every row `sql` selects with `bindings`, as `map` reads it.
fn query_all<T>(
    connection: &Connection,
    sql: &str,
    bindings: &[SqlValue],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    connection
        .prepare(sql)
        .and_then(|mut statement| {
            statement
                .query_map(params_from_iter(bindings), map)?
                .collect()
        })
        .map_err(db_error)
}

const COLUMNS: &str = "id, session_id, method, path, model, status, streamed, receipt_id, verified,
     detail, at, agent, locally_constrained, rewritten, left_device, input_tokens,
     output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, response_interruption,
     image_count, audio_seconds, speech_characters";

fn row_to_activity(row: &Row<'_>) -> rusqlite::Result<RequestActivity> {
    let response_interruption = match row.get::<_, Option<i64>>(20)? {
        None => None,
        Some(1) => Some(ResponseInterruption::ClientCancelled),
        Some(2) => Some(ResponseInterruption::ProtectionRevoked),
        Some(value) => return Err(rusqlite::Error::IntegralValueOutOfRange(20, value)),
    };
    Ok(RequestActivity {
        id: row.get(0)?,
        session_id: row.get(1)?,
        method: row.get(2)?,
        path: row.get(3)?,
        model: row.get(4)?,
        status: row.get(5)?,
        streamed: row.get(6)?,
        receipt_id: row.get(7)?,
        verified: row.get(8)?,
        response_interruption,
        detail: row.get(9)?,
        at: row.get(10)?,
        agent: row.get(11)?,
        local_policy_applied: row.get(12)?,
        rewritten: row.get(13)?,
        left_device: row.get(14)?,
        input_tokens: row.get(15)?,
        output_tokens: row.get(16)?,
        cache_read_tokens: row.get(17)?,
        cache_write_tokens: row.get(18)?,
        cost_usd: row.get(19)?,
        image_count: row.get(21)?,
        audio_seconds: row.get(22)?,
        speech_characters: row.get(23)?,
    })
}

fn optional_number(value: Option<u64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// OWASP CSV injection defense: a cell a spreadsheet would read as a formula
/// gets a leading `'` so it is shown as text. The `csv` writer quotes it.
fn neutralize_formula(value: String) -> String {
    if value.starts_with(['=', '+', '-', '@', '\t', '\r', '\n', '＝', '＋', '－', '＠']) {
        format!("'{value}")
    } else {
        value
    }
}

fn to_i64(value: u64) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| "Usage timestamp is out of range".to_string())
}

fn db_error(error: rusqlite::Error) -> String {
    format!("Cannot read usage: {error}")
}

#[cfg(unix)]
fn secure_file(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .and_then(|file| file.set_permissions(fs::Permissions::from_mode(0o600)))
        .map_err(|error| format!("Cannot secure the usage database: {error}"))
}

#[cfg(not(unix))]
fn secure_file(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, at: u64, agent: &str, model: &str) -> RequestActivity {
        RequestActivity {
            id: id.to_string(),
            session_id: "session-1".to_string(),
            method: "POST".to_string(),
            path: "/v1/responses".to_string(),
            model: Some(model.to_string()),
            status: 200,
            streamed: true,
            receipt_id: Some(format!("receipt-{id}")),
            verified: Some(true),
            response_interruption: None,
            detail: "receipt verified".to_string(),
            at,
            agent: Some(agent.to_string()),
            local_policy_applied: Some(true),
            rewritten: Some(false),
            left_device: true,
            input_tokens: Some(100),
            output_tokens: Some(25),
            cache_read_tokens: Some(10),
            cache_write_tokens: None,
            cost_usd: Some(0.0125),
            image_count: None,
            audio_seconds: None,
            speech_characters: None,
        }
    }

    #[test]
    fn late_receipt_preserves_failed_delivery_and_does_not_count_as_protected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("usage.sqlite3");
        let store = UsageStore::open(path.clone()).unwrap();
        let receipt = item("late", 10, "codex", "model-a");
        let mut failure = receipt.clone();
        failure.status = 504;
        failure.verified = None;
        failure.receipt_id = None;
        failure.detail = "Client delivery timed out".into();
        store.upsert(&failure).unwrap();
        store.upsert(&receipt).unwrap();
        drop(store);
        let store = UsageStore::open(path).unwrap();
        let saved = store.get("late").unwrap().unwrap();
        assert_eq!(saved.status, 504);
        assert_eq!(saved.detail, failure.detail);
        assert_eq!(saved.receipt_id, receipt.receipt_id);
        let summary = store.page(&UsageQuery::default()).unwrap().summary;
        assert_eq!(summary.protected, 0);
        assert_eq!(summary.input_tokens, 100);
        assert!(summary.cost_usd > 0.0);
        let mut withheld = item("proof", 11, "codex", "model-a");
        withheld.status = 502;
        withheld.detail.clear();
        withheld.verified = None;
        store.upsert(&withheld).unwrap();
        withheld.detail = "Response withheld: receipt verification failed".into();
        withheld.verified = Some(false);
        store.upsert(&withheld).unwrap();
        let saved = store.get("proof").unwrap().unwrap();
        assert_eq!(saved.status, 502);
        assert_eq!(saved.detail, withheld.detail);
        assert_eq!(saved.verified, Some(false));
    }

    #[test]
    fn persists_filters_paginates_updates_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        let store = UsageStore::open(path.clone()).unwrap();
        store.upsert(&item("a1", 10, "codex", "model-a")).unwrap();
        store.upsert(&item("b2", 20, "pi", "model-b")).unwrap();
        let dated = store
            .page(&UsageQuery {
                since: Some(10),
                until: Some(20),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(dated.items.len(), 1);
        assert_eq!(dated.items[0].id, "a1");
        assert_eq!(dated.summary.requests, 1);
        assert_eq!(dated.model_series.len(), 1);
        assert_eq!(dated.model_series[0].model.as_deref(), Some("model-a"));
        assert_eq!(
            store.get("a1").unwrap().unwrap().model.as_deref(),
            Some("model-a")
        );
        assert!(store.get("missing").unwrap().is_none());
        let mut discovery = item("catalog", 30, "codex", "catalog-only");
        discovery.path = "/v1/models".to_string();
        store.upsert(&discovery).unwrap();
        let first = store
            .page(&UsageQuery {
                limit: Some(1),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(first.items[0].id, "b2");
        assert!(first.next_cursor.is_some());
        assert_eq!(first.summary.requests, 2);
        assert_eq!(first.summary.input_tokens, 200);
        assert_eq!(first.model_series.len(), 2);
        assert_eq!(
            first
                .model_series
                .iter()
                .map(|point| point.requests)
                .sum::<u64>(),
            first.summary.requests
        );
        assert_eq!(
            first
                .model_series
                .iter()
                .map(|point| point.tokens)
                .sum::<u64>(),
            first.summary.input_tokens + first.summary.output_tokens
        );
        assert_eq!(
            first
                .model_series
                .iter()
                .map(|point| point.cost_usd)
                .sum::<f64>(),
            first.summary.cost_usd
        );
        assert!(!first.models.iter().any(|model| model == "catalog-only"));
        let second = store
            .page(&UsageQuery {
                cursor: first.next_cursor,
                limit: Some(1),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(second.items[0].id, "a1");
        let pi = store
            .page(&UsageQuery {
                agent: Some("pi".into()),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(pi.items.len(), 1);
        drop(store);
        let reopened = UsageStore::open(path).unwrap();
        assert_eq!(
            reopened
                .page(&UsageQuery::default())
                .unwrap()
                .summary
                .requests,
            2
        );
        assert_eq!(reopened.clear().unwrap(), 2);
    }

    #[test]
    fn session_summary_is_complete_beyond_the_activity_preview_limit() {
        let store = UsageStore::memory().unwrap();
        for index in 0..75 {
            let mut record = item(&format!("record-{index}"), index, "codex", "model-a");
            record.session_id = "long-session".to_string();
            store.upsert(&record).unwrap();
        }
        let summary = store.session_summary("long-session").unwrap();
        assert_eq!(summary.requests, 75);
        assert_eq!(summary.input_tokens, 7_500);
        assert_eq!(summary.output_tokens, 1_875);
    }

    #[test]
    fn incremental_totals_match_full_summary_across_delayed_and_corrected_results() {
        let store = UsageStore::memory().unwrap();
        let mut totals = UsageSummary::default();
        for phase in 0..4 {
            let mut batch = Vec::new();
            for n in 0..80 {
                let mut row = item(&format!("request-{n}"), n, "codex", "test");
                row.session_id = if phase == 3 && n % 3 == 0 {
                    "other"
                } else {
                    "active"
                }
                .into();
                row.left_device = n % 5 != 0;
                row.status = if phase == 2 && n % 2 == 0 { 502 } else { 200 };
                row.verified = (phase > 0).then_some(n % 7 != 0);
                row.input_tokens = (phase == 1).then_some(n);
                row.cache_read_tokens = Some(n * 7);
                row.cache_write_tokens = Some(n * 8);
                row.cost_usd = Some(n as f64 / 128.0);
                row.image_count = Some(n % 5);
                row.audio_seconds = Some(n * phase);
                row.speech_characters = Some(n + phase);
                batch.push((row, None));
            }
            for change in store.record(&batch).unwrap() {
                change.apply("active", &mut totals);
            }
            assert_eq!(
                serde_json::json!(totals),
                serde_json::json!(store.session_summary("active").unwrap())
            );
        }
    }

    #[test]
    fn opaque_ids_are_valid_cursor_tiebreakers() {
        let store = UsageStore::memory().unwrap();
        store
            .upsert(&item("tag:request/agent@example", 10, "hermes", "model-a"))
            .unwrap();
        store
            .upsert(&item("older", 9, "hermes", "model-a"))
            .unwrap();
        let first = store
            .page(&UsageQuery {
                limit: Some(1),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(first.items[0].id, "tag:request/agent@example");
        let second = store
            .page(&UsageQuery {
                cursor: first.next_cursor,
                limit: Some(1),
                ..UsageQuery::default()
            })
            .unwrap();
        assert_eq!(second.items[0].id, "older");
    }

    #[cfg(unix)]
    #[test]
    fn usage_accepts_a_linked_parent_but_refuses_a_linked_database() {
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(dir.path(), &alias).unwrap();
        let path = alias.join("usage.sqlite3");
        let store = UsageStore::open(path.clone()).unwrap();
        assert!(store.reader.is_some());
        let link = alias.join("linked.sqlite3");
        std::os::unix::fs::symlink(path, &link).unwrap();
        assert!(UsageStore::open(link).is_err());
    }

    #[test]
    fn a_read_snapshot_does_not_block_recording_or_see_partial_updates() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.sqlite3")).unwrap();
        let mut reader = store.reader.as_ref().unwrap().lock().unwrap();
        let snapshot = reader.transaction().unwrap();
        assert_eq!(summary(&snapshot, "", &[]).unwrap().requests, 0);
        store.upsert(&item("new", 10, "codex", "model-a")).unwrap();
        assert_eq!(summary(&snapshot, "", &[]).unwrap().requests, 0);
        snapshot.commit().unwrap();
        assert_eq!(summary(&reader, "", &[]).unwrap().requests, 1);
    }

    #[test]
    fn export_columns_align_and_filters_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.sqlite3")).unwrap();
        store.upsert(&item("a1", 10, "codex", "model-a")).unwrap();
        let output = dir.path().join("usage.csv");
        assert_eq!(
            store.export_csv(&UsageQuery::default(), &output).unwrap(),
            1
        );
        let csv = fs::read_to_string(&output).unwrap();
        assert!(store.export_csv(&UsageQuery::default(), &output).is_err());
        assert_eq!(fs::read_to_string(&output).unwrap(), csv);
        let mut lines = csv.lines();
        assert_eq!(lines.next().unwrap().split(',').count(), 21);
        assert_eq!(lines.next().unwrap().split(',').count(), 21);
        assert!(store
            .page(&UsageQuery {
                cursor: Some("not-a-cursor".to_string()),
                ..UsageQuery::default()
            })
            .unwrap_err()
            .contains("Invalid usage cursor"));

        let mut unsafe_record = item("formula", 11, "codex", "=MODEL()");
        unsafe_record.detail = "+SUM(1,1)".to_string();
        store.upsert(&unsafe_record).unwrap();
        let output = dir.path().join("safe-usage.csv");
        store.export_csv(&UsageQuery::default(), &output).unwrap();
        let csv = fs::read_to_string(output).unwrap();
        assert!(csv.contains("'=MODEL()"));
        assert!(csv.contains("\"'+SUM(1,1)\""));
        for formula in ["\t=1+2", "＝1+2", "-1+2"] {
            assert_eq!(neutralize_formula(formula.into()), format!("'{formula}"));
        }
    }

    #[test]
    fn migrations_are_valid() {
        MIGRATIONS.validate().unwrap();
    }

    #[test]
    fn a_0_1_database_adopts_the_versioned_schema_with_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        {
            // 0.1 created the version 1 tables without setting user_version.
            let old = Connection::open(&path).unwrap();
            old.execute_batch(SCHEMA_V1).unwrap();
            old.execute(
                "INSERT INTO usage_records (id, session_id, at, method, path, status, streamed, detail, left_device, updated_at)
                 VALUES ('kept', 'session-0', 5, 'POST', '/v1/responses', 200, 0, '', 1, 5)",
                [],
            )
            .unwrap();
        }
        let store = UsageStore::open(path.clone()).unwrap();
        assert_eq!(store.get("kept").unwrap().unwrap().session_id, "session-0");
        // Migration 2 added the receipt column.
        store
            .record(&[(store.get("kept").unwrap().unwrap(), Some("{}".into()))])
            .unwrap();
        assert_eq!(store.receipt("kept").unwrap(), Some(Some("{}".to_string())));
        let version: i64 = store
            .lock()
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS_SLICE.len() as i64);
        drop(store);
        // A database from a newer release is refused, not silently rewritten.
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", MIGRATIONS_SLICE.len() + 1)
            .unwrap();
        assert!(UsageStore::open(path).is_err());
    }

    #[test]
    fn opens_the_0_12_2_database_with_its_session_and_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        let receipt = "{\"api_version\":\"aci/1\"}";
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(SCHEMA_V1).unwrap();
            old.execute_batch(
                "ALTER TABLE usage_records ADD COLUMN receipt TEXT;
                 PRAGMA user_version = 2;
                 INSERT INTO active_session VALUES (1, 'session-2', 5);",
            )
            .unwrap();
            old.execute(
                "INSERT INTO usage_records (id, session_id, at, method, path, status, streamed, detail, left_device, updated_at, receipt)
                 VALUES ('kept', 'session-2', 5, 'POST', '/v1/responses', 200, 0, '', 1, 5, ?1)",
                [receipt],
            )
            .unwrap();
        }
        let store = UsageStore::open(path).unwrap();
        assert_eq!(
            store.active_session().unwrap(),
            Some(("session-2".into(), 5))
        );
        let kept = store.get("kept").unwrap().unwrap();
        assert_eq!(kept.session_id, "session-2");
        assert_eq!(kept.response_interruption, None);
        assert_eq!(store.receipt("kept").unwrap(), Some(Some(receipt.into())));
    }

    #[test]
    fn a_version_3_database_gains_media_usage_with_old_rows_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(SCHEMA_V1).unwrap();
            old.execute_batch(
                "ALTER TABLE usage_records ADD COLUMN receipt TEXT;
                 ALTER TABLE usage_records ADD COLUMN response_interruption INTEGER CHECK (response_interruption IN (1, 2));
                 PRAGMA user_version = 3;
                 INSERT INTO usage_records (id, session_id, at, method, path, status, streamed, detail, left_device, input_tokens, updated_at)
                 VALUES ('old', 'session-3', 5, 'POST', '/v1/responses', 200, 0, '', 1, 40, 5);",
            )
            .unwrap();
        }
        let store = UsageStore::open(path).unwrap();
        let old = store.get("old").unwrap().unwrap();
        assert_eq!(
            (old.input_tokens, old.image_count, old.audio_seconds),
            (Some(40), None, None)
        );
        let mut image = item("image", 6, "local-tools", "image-model");
        image.path = "/v1/images/generations".into();
        (image.input_tokens, image.output_tokens, image.image_count) = (Some(0), Some(0), Some(2));
        store.upsert(&image).unwrap();
        // A later event without usage keeps the count.
        image.image_count = None;
        store.upsert(&image).unwrap();
        let mut audio = item("audio", 7, "local-tools", "audio-model");
        (audio.input_tokens, audio.output_tokens, audio.audio_seconds) = (None, None, Some(65));
        store.upsert(&audio).unwrap();
        let mut speech = item("speech", 8, "local-tools", "speech-model");
        speech.speech_characters = Some(42);
        store.upsert(&speech).unwrap();
        assert_eq!(store.get("image").unwrap().unwrap().image_count, Some(2));
        let page = store.page(&UsageQuery::default()).unwrap();
        assert_eq!(
            (
                page.summary.image_count,
                page.summary.audio_seconds,
                page.summary.speech_characters
            ),
            (2, 65, 42)
        );
    }

    #[test]
    fn keeps_the_checked_receipt_document_verbatim() {
        let store = UsageStore::memory().unwrap();
        store.upsert(&item("a1", 10, "codex", "model-a")).unwrap();
        assert_eq!(store.receipt("a1").unwrap(), Some(None));
        let document = "{\"api_version\": \"aci/1\",\n  \"served_at\": 1750000000}";
        store
            .record(&[(item("a1", 10, "codex", "model-a"), Some(document.into()))])
            .unwrap();
        // Later events for the record do not clear it.
        store.upsert(&item("a1", 10, "codex", "model-a")).unwrap();
        assert_eq!(
            store.receipt("a1").unwrap(),
            Some(Some(document.to_string()))
        );
        assert_eq!(store.receipt("missing").unwrap(), None);
        store.clear().unwrap();
        assert_eq!(store.receipt("a1").unwrap(), None);
    }

    #[test]
    fn memory_store_supports_the_same_queries() {
        let store = UsageStore::memory().unwrap();
        store.upsert(&item("a1", 10, "hermes", "model-a")).unwrap();
        assert_eq!(
            store.page(&UsageQuery::default()).unwrap().summary.requests,
            1
        );
    }
}
