//! Durable online state. Never use display names as account credentials.
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use crate::ratings::{whole, Finisher, RaceRecord, RatingTable, SCOPES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

/// `Invalid` is a refused request whose message may be shown to the client;
/// `Internal` is a database or I/O fault, logged but never shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Invalid(String),
    Internal(String),
}
impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::Internal(m) => f.write_str(m),
        }
    }
}
impl From<&str> for StoreError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.into())
    }
}
impl From<String> for StoreError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}
impl From<StoreError> for String {
    fn from(error: StoreError) -> Self {
        error.to_string()
    }
}
pub type Result<T> = std::result::Result<T, StoreError>;
pub struct Store {
    db: Mutex<Connection>,
    /// REP table replayed from accepted races; `None` until next needed.
    ratings: Mutex<Option<Arc<RatingTable>>>,
    /// Bumped whenever an accepted race appears or disappears, so a replay
    /// that overlapped the change is not cached.
    ratings_generation: AtomicU64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Player {
    #[serde(skip)]
    pub id: i64,
    pub player_id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_seen: i64,
    pub banned_until: i64,
    pub muted_until: i64,
}
#[derive(Debug, Serialize)]
pub struct Identity {
    pub player_id: i64,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct News {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub published_at: Option<i64>,
    pub updated_at: i64,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PlayerStats {
    pub player_id: i64,
    pub name: String,
    pub races: u32,
    pub wins: u32,
    pub losses: u32,
    pub dnfs: u32,
    pub total_time_ms: u64,
    pub total_score: u64,
    /// Elo score for the mode (0 when unranked); see `ratings.rs`.
    #[serde(default)]
    pub rep: u32,
    /// Leaderboard position by REP among players who are not banned; 0 when unranked.
    #[serde(default)]
    pub rating: u32,
    /// Mean pre-race REP of the opponents faced.
    #[serde(default)]
    pub opponent_rep: u32,
    /// Mean current Rating of the opponents faced, counting each race.
    #[serde(default)]
    pub opponent_rating: u32,
}
/// Modes: 1 Circuit, 2 Sprint, 3 Drag, 4 Drift; 0 means all modes in queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceResult {
    pub player_id: i64,
    pub position: u32,
    pub time_ms: Option<u64>,
    #[serde(default)]
    pub best_lap_ms: Option<u64>,
    pub score: Option<u64>,
    pub status: String,
    /// Native car model index, shown on per-track leaderboards.
    #[serde(default)]
    pub car: Option<u8>,
}
/// One row of a per-track leaderboard: best lap (ms) or drift score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackRecord {
    pub name: String,
    pub value: u64,
    pub direction: u8,
    pub car: u8,
}
#[derive(Debug, Serialize)]
pub struct RaceOutcome {
    pub race_id: i64,
    pub status: String,
}

const PLAYER_COLS: &str = "id,name,created_at,last_seen,banned_until,muted_until";
const RENAME_COOLDOWN: i64 = 86400;
fn poisoned() -> StoreError {
    StoreError::Internal("online ratings lock poisoned".into())
}
/// A scope's leaderboard order with the table it was computed from.
struct Board {
    table: Arc<RatingTable>,
    scope: usize,
    order: Vec<i64>,
    positions: HashMap<i64, u32>,
}
impl Board {
    fn rate(&self, stats: PlayerStats) -> PlayerStats {
        let Some(standing) = self.table.scopes[self.scope].get(&stats.player_id) else {
            return stats;
        };
        let (sum, count) = standing
            .opponents
            .iter()
            .filter_map(|(id, n)| self.positions.get(id).map(|pos| (u64::from(*pos) * u64::from(*n), u64::from(*n))))
            .fold((0, 0), |(s, c), (ps, n)| (s + ps, c + n));
        PlayerStats {
            rep: whole(standing.rep),
            rating: self.positions.get(&stats.player_id).copied().unwrap_or(0),
            opponent_rep: whole(standing.opponent_rep()),
            opponent_rating: if count == 0 { 0 } else { (sum as f64 / count as f64).round() as u32 },
            ..stats
        }
    }
}
fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError::Internal(e.to_string())
}
fn now() -> i64 {
    Utc::now().timestamp()
}
fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn random_token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}
fn player_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Player> {
    Ok(Player {
        id: row.get(0)?,
        player_id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
        last_seen: row.get(3)?,
        banned_until: row.get(4)?,
        muted_until: row.get(5)?,
    })
}
fn validate_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 12
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err("name must contain 1–12 letters, digits, underscores or hyphens".into());
    }
    Ok(name)
}
fn sanitize_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(12)
        .collect();
    if s.is_empty() {
        "Player".into()
    } else {
        s
    }
}
fn available_name(tx: &Transaction<'_>, name: &str) -> Result<String> {
    let base = sanitize_name(name);
    for suffix in 1..=1_000_000 {
        let candidate = if suffix == 1 {
            base.clone()
        } else {
            let end = format!("_{suffix}");
            format!("{}{}", &base[..base.len().min(12 - end.len())], end)
        };
        let taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM players WHERE name=?1 COLLATE NOCASE)",
                [&candidate],
                |r| r.get(0),
            )
            .map_err(err)?;
        if !taken {
            return Ok(candidate);
        }
    }
    Err("no available name".into())
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path != Path::new(":memory:") {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(err)?;
            }
        }
        let mut db = Connection::open(path).map_err(err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;",
        )
        .map_err(err)?;
        let version: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(err)?;
        if version > 4 {
            return Err("online database was created by a newer server".into());
        }
        if version == 0 {
            let tx = db.transaction().map_err(err)?;
            tx.execute_batch(include_str!("store_schema.sql"))
                .map_err(err)?;
            tx.commit().map_err(err)?;
        }
        if version < 2 {
            db.execute_batch("BEGIN IMMEDIATE; CREATE TABLE message_audience(message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,player_id INTEGER NOT NULL REFERENCES players(id),PRIMARY KEY(message_id,player_id)); PRAGMA user_version=2; COMMIT;").map_err(err)?;
        }
        if version < 3 {
            db.execute_batch("BEGIN IMMEDIATE; ALTER TABLE race_players ADD COLUMN best_lap_ms INTEGER; CREATE TABLE result_rejections(id INTEGER PRIMARY KEY,reporter_id INTEGER,race_id INTEGER,reason TEXT NOT NULL,created_at INTEGER NOT NULL); PRAGMA user_version=3; COMMIT;").map_err(err)?;
        }
        if version < 4 {
            db.execute_batch("BEGIN IMMEDIATE; ALTER TABLE race_players ADD COLUMN car INTEGER; PRAGMA user_version=4; COMMIT;").map_err(err)?;
        }
        // Presence is transient; no session from the previous process is alive.
        db.execute("DELETE FROM presence", []).map_err(err)?;
        // A restarted server cannot accept reports for its old in-memory races.
        db.execute(
            "UPDATE races SET status='incomplete' WHERE status='pending'",
            [],
        )
        .map_err(err)?;
        Ok(Self {
            db: Mutex::new(db),
            ratings: Mutex::new(None),
            ratings_generation: AtomicU64::new(0),
        })
    }
    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| StoreError::Internal("online database lock poisoned".into()))
    }
    pub fn identity(&self, name: &str, credential: Option<&str>) -> Result<Identity> {
        if let Some(credential) = credential {
            let p = self.authenticate(credential)?;
            return Ok(Identity {
                player_id: p.player_id,
                name: p.name,
                credential: None,
            });
        }
        let token = random_token();
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let name = available_name(&tx, name)?;
        tx.execute(
            "INSERT INTO players(name,credential_hash,created_at,last_seen) VALUES(?1,?2,?3,?3)",
            params![name, digest(&token), now()],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO name_history(player_id,name,changed_at) VALUES(?1,?2,?3)",
            params![id, name, now()],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(Identity {
            player_id: id,
            name,
            credential: Some(token),
        })
    }
    pub fn authenticate(&self, token: &str) -> Result<Player> {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid credential".into());
        }
        let db = self.lock()?;
        let p = db
            .query_row(
                &format!("SELECT {PLAYER_COLS} FROM players WHERE credential_hash=?1"),
                [digest(token)],
                player_row,
            )
            .optional()
            .map_err(err)?
            .ok_or("invalid credential")?;
        if p.banned_until > now() {
            return Err("account restricted".into());
        }
        Ok(p)
    }
    pub fn player(&self, id: i64) -> Result<Player> {
        self.lock()?
            .query_row(
                &format!("SELECT {PLAYER_COLS} FROM players WHERE id=?1"),
                [id],
                player_row,
            )
            .optional()
            .map_err(err)?
            .ok_or_else(|| "player not found".into())
    }
    pub fn find_player(&self, name: &str) -> Result<Player> {
        self.lock()?
            .query_row(
                &format!("SELECT {PLAYER_COLS} FROM players WHERE name=?1 COLLATE NOCASE"),
                [name],
                player_row,
            )
            .optional()
            .map_err(err)?
            .ok_or_else(|| "player not found".into())
    }
    pub fn rename(&self, id: i64, requested: &str) -> Result<Player> {
        let name = validate_name(requested)?;
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let (old, last): (String, i64) = tx
            .query_row(
                "SELECT name,renamed_at FROM players WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        if old == name {
            drop(tx);
            drop(db);
            return self.player(id);
        }
        if last > now() - RENAME_COOLDOWN {
            return Err("online name can be changed once every 24 hours".into());
        }
        let taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM players WHERE name=?1 COLLATE NOCASE AND id<>?2)",
                params![name, id],
                |r| r.get(0),
            )
            .map_err(err)?;
        if taken {
            return Err("online name is already taken".into());
        }
        tx.execute(
            "UPDATE players SET name=?1,renamed_at=?2 WHERE id=?3",
            params![name, now(), id],
        )
        .map_err(err)?;
        tx.execute(
            "INSERT INTO name_history(player_id,name,changed_at) VALUES(?1,?2,?3)",
            params![id, name, now()],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        drop(db);
        self.player(id)
    }
    pub fn presence(&self, player_id: i64, session: &str, state: &str) -> Result<()> {
        if !matches!(state, "online" | "lobby" | "race" | "offline") || session.len() > 128 {
            return Err("invalid presence".into());
        }
        let db = self.lock()?;
        if state == "offline" {
            db.execute(
                "DELETE FROM presence WHERE session=?1 AND player_id=?2",
                params![session, player_id],
            )
            .map_err(err)?;
        } else {
            db.execute("INSERT INTO presence(session,player_id,state,since,seen) VALUES(?1,?2,?3,?4,?4) ON CONFLICT(session) DO UPDATE SET player_id=excluded.player_id,state=excluded.state,seen=excluded.seen",params![session,player_id,state,now()]).map_err(err)?;
        }
        db.execute(
            "UPDATE players SET last_seen=?1 WHERE id=?2",
            params![now(), player_id],
        )
        .map_err(err)?;
        Ok(())
    }
    pub fn news_entries(&self, drafts: bool) -> Result<Vec<News>> {
        let db = self.lock()?;
        let mut stmt = db.prepare("SELECT id,title,body,published_at,updated_at FROM news WHERE ?1 OR published_at<=?2 ORDER BY COALESCE(published_at,updated_at) DESC,id DESC LIMIT 100").map_err(err)?;
        let rows = stmt
            .query_map(params![drafts, now()], |r| {
                Ok(News {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    body: r.get(2)?,
                    published_at: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })
            .map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
    }
    pub fn upsert_news(
        &self,
        admin: &str,
        id: Option<i64>,
        title: &str,
        body: &str,
        published_at: Option<i64>,
    ) -> Result<i64> {
        if title.trim().is_empty() || title.len() > 160 || body.len() > 16000 {
            return Err("invalid news title or body".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        let id = if let Some(id) = id {
            if tx
                .execute(
                    // Editing a published item keeps its original date;
                    // unpublishing clears it.
                    "UPDATE news SET title=?1,body=?2,published_at=CASE WHEN ?3 IS NULL THEN NULL ELSE COALESCE(published_at,?3) END,updated_at=?4 WHERE id=?5",
                    params![title, body, published_at, now(), id],
                )
                .map_err(err)?
                == 0
            {
                return Err("news not found".into());
            }
            id
        } else {
            tx.execute(
                "INSERT INTO news(title,body,published_at,updated_at) VALUES(?1,?2,?3,?4)",
                params![title, body, published_at, now()],
            )
            .map_err(err)?;
            tx.last_insert_rowid()
        };
        audit(
            &tx,
            admin,
            "news.save",
            &id.to_string(),
            &json!({"title":title,"published_at":published_at}),
        )?;
        tx.commit().map_err(err)?;
        Ok(id)
    }
    pub fn delete_news(&self, admin: &str, id: i64) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        if tx
            .execute("DELETE FROM news WHERE id=?1", [id])
            .map_err(err)?
            == 0
        {
            return Err("news not found".into());
        }
        audit(&tx, admin, "news.delete", &id.to_string(), &json!({}))?;
        tx.commit().map_err(err)
    }
    pub fn race_start(
        &self,
        mode: u8,
        track: &str,
        settings: &str,
        ranked: bool,
        players: &[i64],
    ) -> Result<i64> {
        if !(1..=4).contains(&mode)
            || track.is_empty()
            || track.len() > 128
            || settings.len() > 8192
            || players.len() < 2
            || players.len() > 8
            || players.iter().collect::<HashSet<_>>().len() != players.len()
        {
            return Err("invalid race configuration".into());
        }
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        for id in players {
            let banned: i64 = tx
                .query_row("SELECT banned_until FROM players WHERE id=?1", [id], |r| {
                    r.get(0)
                })
                .map_err(err)?;
            if banned > now() {
                return Err("restricted race participant".into());
            }
            let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM race_players rp JOIN races r ON r.id=rp.race_id WHERE rp.player_id=?1 AND r.status='pending' AND r.ranked=1 AND r.started_at>?2)",params![id,now()-7200],|r|r.get(0)).map_err(err)?;
            if ranked && active {
                return Err("player already participating in a ranked race".into());
            }
        }
        tx.execute("INSERT INTO races(mode,track,settings,ranked,started_at,status) VALUES(?1,?2,?3,?4,?5,'pending')",params![mode,track,settings,ranked,now()]).map_err(err)?;
        let id = tx.last_insert_rowid();
        for p in players {
            tx.execute(
                "INSERT INTO race_players(race_id,player_id) VALUES(?1,?2)",
                params![id, p],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(id)
    }
    pub fn submit_result(
        &self,
        reporter: i64,
        race_id: i64,
        results: &[RaceResult],
    ) -> Result<RaceOutcome> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let (mode, started, status): (u8, i64, String) = tx
            .query_row(
                "SELECT mode,started_at,status FROM races WHERE id=?1",
                [race_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(err)?
            .ok_or("race not found")?;
        let players: Vec<i64> = {
            let mut s = tx
                .prepare("SELECT player_id FROM race_players WHERE race_id=?1 ORDER BY player_id")
                .map_err(err)?;
            let out = s
                .query_map([race_id], |r| r.get(0))
                .map_err(err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(err)?;
            out
        };
        if !players.contains(&reporter) {
            return Err("reporter was not a race participant".into());
        }
        let mut canonical = results.to_vec();
        canonical.sort_by_key(|r| r.player_id);
        if canonical.iter().map(|r| r.player_id).collect::<Vec<_>>() != players {
            return Err("results must describe every race participant exactly once".into());
        }
        if canonical
            .iter()
            .map(|r| r.position)
            .collect::<HashSet<_>>()
            .len()
            != players.len()
        {
            return Err("duplicate finishing positions".into());
        }
        let elapsed_ms = (now() - started).max(0) as u64 * 1000 + 15_000;
        for r in &canonical {
            if r.position == 0
                || r.position as usize > players.len()
                || !matches!(r.status.as_str(), "finished" | "dnf")
            {
                return Err("invalid race result".into());
            }
            if r.status == "finished"
                && (r.time_ms.is_none()
                    || r.time_ms
                        .is_some_and(|t| t < 1000 || t > 7_200_000 || t > elapsed_ms))
            {
                return Err("implausible finishing time".into());
            }
            if r.status == "dnf" && (r.time_ms.is_some() || r.score.is_some()) {
                return Err("DNF must not contain a time or score".into());
            }
            if r.best_lap_ms
                .is_some_and(|t| t < 1000 || r.time_ms.is_none_or(|total| t > total))
            {
                return Err("invalid best lap time".into());
            }
            if mode == 4 && r.status == "finished" && r.score.is_none()
                || r.score.is_some_and(|s| s > 1_000_000_000)
            {
                return Err("invalid drift score".into());
            }
            if mode != 4 && r.score.is_some_and(|s| s != 0) {
                return Err("score supplied for a timed race".into());
            }
        }
        let mut ordered = canonical.clone();
        ordered.sort_by_key(|r| r.position);
        for pair in ordered.windows(2) {
            if pair[0].status == "dnf" && pair[1].status == "finished" {
                return Err("DNF cannot finish ahead of a finisher".into());
            }
            if pair.iter().all(|r| r.status == "finished")
                && (if mode == 4 {
                    pair[0].score < pair[1].score
                } else {
                    pair[0].time_ms > pair[1].time_ms
                })
            {
                return Err("positions do not match times or scores".into());
            }
        }
        let payload = serde_json::to_string(&canonical).map_err(err)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT payload FROM result_reports WHERE race_id=?1 AND reporter_id=?2",
                params![race_id, reporter],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(previous) = previous {
            if previous != payload {
                return Err("a submitted race report cannot be changed".into());
            }
            return Ok(RaceOutcome { race_id, status });
        }
        if status != "pending" {
            return Err(format!("race is {status}").into());
        }
        if now() - started > 7200 {
            return Err("race report expired".into());
        }
        tx.execute("INSERT INTO result_reports(race_id,reporter_id,payload,reported_at) VALUES(?1,?2,?3,?4)",params![race_id,reporter,payload,now()]).map_err(err)?;
        let (count, variants): (u32, u32) = tx
            .query_row(
                "SELECT COUNT(*),COUNT(DISTINCT payload) FROM result_reports WHERE race_id=?1",
                [race_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        let outcome = if variants > 1 {
            "disputed"
        } else if count as usize == players.len() {
            "accepted"
        } else {
            "pending"
        };
        if outcome == "accepted" {
            for r in &canonical {
                tx.execute("UPDATE race_players SET position=?1,time_ms=?2,score=?3,finish_status=?4,best_lap_ms=?7,car=?8 WHERE race_id=?5 AND player_id=?6",params![r.position,r.time_ms.map(|v|v as i64),r.score.map(|v|v as i64),r.status,race_id,r.player_id,r.best_lap_ms.map(|v|v as i64),r.car]).map_err(err)?;
            }
        }
        tx.execute(
            "UPDATE races SET status=?1 WHERE id=?2",
            params![outcome, race_id],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        if outcome == "accepted" {
            self.invalidate_ratings();
        }
        Ok(RaceOutcome {
            race_id,
            status: outcome.into(),
        })
    }
    pub fn race_status(&self, race_id: i64) -> Result<String> {
        self.lock()?
            .query_row("SELECT status FROM races WHERE id=?1", [race_id], |r| r.get(0))
            .map_err(err)
    }
    pub fn finish_race(&self, race_id: i64) -> Result<()> {
        self.lock()?
            .execute(
                "UPDATE races SET status='incomplete' WHERE id=?1 AND status='pending'",
                [race_id],
            )
            .map_err(err)?;
        Ok(())
    }
    /// Tests cannot wait for a plausible race duration.
    #[cfg(test)]
    pub fn backdate_race(&self, race_id: i64, seconds: i64) {
        self.lock()
            .unwrap()
            .execute(
                "UPDATE races SET started_at=started_at-?1 WHERE id=?2",
                params![seconds, race_id],
            )
            .unwrap();
    }
    pub fn log_result_rejection(
        &self,
        reporter: Option<i64>,
        race_id: Option<i64>,
        reason: &str,
    ) -> Result<()> {
        let db = self.lock()?;
        db.execute("INSERT INTO result_rejections(reporter_id,race_id,reason,created_at) VALUES(?1,?2,?3,?4)",params![reporter,race_id,reason.chars().take(500).collect::<String>(),now()]).map_err(err)?;
        db.execute(
            "DELETE FROM result_rejections WHERE created_at<?1",
            [now() - 30 * 86400],
        )
        .map_err(err)?;
        Ok(())
    }
    pub fn stats(&self, player_id: i64, mode: u8) -> Result<PlayerStats> {
        let p = self.player(player_id)?;
        let board = self.standings(mode)?;
        let db = self.lock()?;
        let stats = aggregate_stats(&db, player_id, &p.name, mode)?;
        Ok(board.rate(stats))
    }
    /// Forget the REP table; call after a race becomes or stops being accepted.
    fn invalidate_ratings(&self) {
        self.ratings_generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut cached) = self.ratings.lock() {
            *cached = None;
        }
    }
    fn rating_table(&self) -> Result<Arc<RatingTable>> {
        let generation = self.ratings_generation.load(Ordering::SeqCst);
        if let Some(table) = self.ratings.lock().map_err(|_| poisoned())?.as_ref() {
            return Ok(table.clone());
        }
        // Replay without holding the cache lock: invalidation takes the
        // cache lock while the database lock is held.
        let races = {
            let db = self.lock()?;
            let mut s = db.prepare("SELECT r.id,r.mode,rp.player_id,rp.position,rp.finish_status FROM races r JOIN race_players rp ON rp.race_id=r.id WHERE r.status='accepted' AND r.ranked=1 ORDER BY r.id,rp.position,rp.player_id").map_err(err)?;
            let rows = s
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, u8>(1)?,
                        Finisher {
                            player_id: r.get(2)?,
                            position: r.get::<_, Option<u32>>(3)?.unwrap_or(u32::MAX),
                            dnf: r.get::<_, Option<String>>(4)?.as_deref() != Some("finished"),
                        },
                    ))
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            let mut races: Vec<(i64, RaceRecord)> = Vec::new();
            for (id, mode, finisher) in rows {
                match races.last_mut() {
                    Some((last, race)) if *last == id => race.players.push(finisher),
                    _ => races.push((id, RaceRecord { mode, players: vec![finisher] })),
                }
            }
            races.into_iter().map(|(_, race)| race).collect::<Vec<_>>()
        };
        let table = Arc::new(RatingTable::replay(&races));
        let mut cached = self.ratings.lock().map_err(|_| poisoned())?;
        if self.ratings_generation.load(Ordering::SeqCst) == generation {
            *cached = Some(table.clone());
        }
        Ok(table)
    }
    /// Ranked players of a scope (0 = all modes) in leaderboard order:
    /// REP, then races, then oldest account. Banned players are left out.
    fn standings(&self, mode: u8) -> Result<Board> {
        let scope = usize::from(mode);
        if scope >= SCOPES {
            return Err("invalid mode".into());
        }
        let table = self.rating_table()?;
        let banned: HashSet<i64> = {
            let db = self.lock()?;
            let mut s = db
                .prepare("SELECT id FROM players WHERE banned_until>?1")
                .map_err(err)?;
            let ids = s
                .query_map([now()], |r| r.get(0))
                .map_err(err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(err)?;
            ids
        };
        let mut order: Vec<i64> = table.scopes[scope]
            .keys()
            .copied()
            .filter(|id| !banned.contains(id))
            .collect();
        let standing = |id: &i64| &table.scopes[scope][id];
        order.sort_by(|a, b| {
            standing(b)
                .rep
                .total_cmp(&standing(a).rep)
                .then(standing(b).races.cmp(&standing(a).races))
                .then(a.cmp(b))
        });
        let positions = order
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u32 + 1))
            .collect();
        Ok(Board { table, scope, order, positions })
    }
    /// Top ten players on one track: lowest best lap, or highest drift score
    /// in mode 4. Each player appears once, with the car and direction of
    /// their best accepted ranked result.
    pub fn track_leaderboard(&self, mode: u8, track: &str) -> Result<Vec<TrackRecord>> {
        let db = self.lock()?;
        let order = if mode == 4 { "DESC" } else { "ASC" };
        let value = if mode == 4 { "rp.score" } else { "COALESCE(rp.best_lap_ms,rp.time_ms)" };
        let sql = format!(
            "SELECT name,value,direction,car FROM (SELECT p.name,{value} AS value,\
             COALESCE(CASE WHEN json_valid(r.settings) THEN json_extract(r.settings,'$.direction') END,0) AS direction,COALESCE(rp.car,0) AS car,\
             ROW_NUMBER() OVER (PARTITION BY rp.player_id ORDER BY {value} {order},r.id) AS n \
             FROM race_players rp JOIN races r ON r.id=rp.race_id JOIN players p ON p.id=rp.player_id \
             WHERE r.status='accepted' AND r.ranked=1 AND r.mode=?1 AND r.track=?2 \
             AND rp.finish_status='finished' AND {value} IS NOT NULL AND p.banned_until<=?3) \
             WHERE n=1 ORDER BY value {order},name LIMIT 10"
        );
        let mut s = db.prepare(&sql).map_err(err)?;
        let rows = s
            .query_map(params![mode, track, now()], |r| {
                Ok(TrackRecord {
                    name: r.get(0)?,
                    value: r.get::<_, i64>(1)?.max(0) as u64,
                    direction: r.get::<_, i64>(2)?.clamp(0, 255) as u8,
                    car: r.get::<_, i64>(3)?.clamp(0, 255) as u8,
                })
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        Ok(rows)
    }
    pub fn leaderboard(&self, mode: u8, limit: u32, offset: u32) -> Result<Vec<PlayerStats>> {
        let board = self.standings(mode)?;
        let db = self.lock()?;
        board
            .order
            .iter()
            .skip(offset as usize)
            .take(limit.min(100) as usize)
            .map(|&id| {
                let name: String = db
                    .query_row("SELECT name FROM players WHERE id=?1", [id], |r| r.get(0))
                    .map_err(err)?;
                Ok(board.rate(aggregate_stats(&db, id, &name, mode)?))
            })
            .collect()
    }
    pub fn records(&self, player_id: i64) -> Result<Value> {
        let db = self.lock()?;
        let mut s=db.prepare("SELECT r.mode,r.track,r.settings,MIN(rp.time_ms),MAX(rp.score),COUNT(*),MIN(rp.best_lap_ms) FROM races r JOIN race_players rp ON rp.race_id=r.id WHERE r.status='accepted' AND r.ranked=1 AND rp.player_id=?1 AND rp.finish_status='finished' GROUP BY r.mode,r.track,r.settings ORDER BY r.mode,r.track LIMIT 1000").map_err(err)?;
        let rows=s.query_map([player_id],|r|Ok(json!({"mode":r.get::<_,u8>(0)?,"track":r.get::<_,String>(1)?,"settings":r.get::<_,String>(2)?,"best_time_ms":r.get::<_,Option<i64>>(3)?,"best_score":r.get::<_,Option<i64>>(4)?,"finishes":r.get::<_,u32>(5)?,"best_lap_ms":r.get::<_,Option<i64>>(6)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        Ok(json!(rows))
    }
    pub fn add_message(
        &self,
        sender: i64,
        recipient: Option<i64>,
        room: &str,
        body: &str,
    ) -> Result<i64> {
        if body.is_empty() || body.len() > 2048 || room.len() > 128 {
            return Err("invalid message".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        let (name, mute, ban): (String, i64, i64) = tx
            .query_row(
                "SELECT name,muted_until,banned_until FROM players WHERE id=?1",
                [sender],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(err)?;
        if mute > now() || ban > now() {
            return Err("messaging restricted".into());
        }
        tx.execute("INSERT INTO messages(sender_id,sender_name,recipient_id,room,body,sent_at) VALUES(?1,?2,?3,?4,?5,?6)",params![sender,name,recipient,room,body,now()]).map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.execute("DELETE FROM messages WHERE sent_at<?1", [now() - 7 * 86400])
            .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(id)
    }
    /// Record the authenticated players to whom this public message was relayed.
    pub fn message_audience(&self, message: i64, players: &[i64]) -> Result<()> {
        if players.len() > 2045 {
            return Err("invalid message audience".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        for player in players {
            tx.execute(
                "INSERT OR IGNORE INTO message_audience(message_id,player_id) VALUES(?1,?2)",
                params![message, player],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }
    pub fn file_report(
        &self,
        reporter: i64,
        target: i64,
        reason: &str,
        message_ids: &[i64],
        race_id: Option<i64>,
    ) -> Result<i64> {
        if reporter == target
            || reason.trim().is_empty()
            || reason.len() > 2000
            || message_ids.len() > 20
        {
            return Err("invalid report".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        let recent: u32 = tx
            .query_row(
                "SELECT COUNT(*) FROM reports WHERE reporter_id=?1 AND created_at>?2",
                params![reporter, now() - 3600],
                |r| r.get(0),
            )
            .map_err(err)?;
        if recent >= 10 {
            return Err("report limit reached; try again later".into());
        }
        let mut evidence = Vec::new();
        for id in message_ids {
            let (recipient, sender): (Option<i64>, i64) = tx
                .query_row(
                    "SELECT recipient_id,sender_id FROM messages WHERE id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(err)?
                .ok_or("message no longer available")?;
            if recipient.is_some() && recipient != Some(reporter) && sender != reporter {
                return Err("cannot report another player's private conversation".into());
            }
            if recipient.is_none() {
                let visible:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM message_audience WHERE message_id=?1 AND player_id=?2)",params![id,reporter],|r|r.get(0)).map_err(err)?;
                if !visible {
                    return Err("message was not visible to the reporter".into());
                }
            }
            if sender != target && recipient != Some(target) {
                return Err("message does not involve reported player".into());
            }
            let (room, sent): (String, i64) = tx
                .query_row("SELECT room,sent_at FROM messages WHERE id=?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .map_err(err)?;
            let mut s=tx.prepare("SELECT id,sender_id,sender_name,recipient_id,room,body,sent_at FROM messages WHERE sent_at BETWEEN ?1 AND ?2 AND ((?3 IS NULL AND recipient_id IS NULL AND room=?4 AND EXISTS(SELECT 1 FROM message_audience a WHERE a.message_id=messages.id AND a.player_id=?6)) OR (?3 IS NOT NULL AND ((sender_id=?5 AND recipient_id=?3) OR (sender_id=?3 AND recipient_id=?5)))) ORDER BY id LIMIT 50").map_err(err)?;
            let rows = s
                .query_map(
                    params![sent - 120, sent + 120, recipient, room, sender, reporter],
                    message_row,
                )
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            evidence.push(json!({"reported_message":id,"context":rows}));
        }
        if let Some(race) = race_id {
            let member: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM race_players WHERE race_id=?1 AND player_id=?2)",
                    params![race, reporter],
                    |r| r.get(0),
                )
                .map_err(err)?;
            if !member {
                return Err("reporter was not in the reported race".into());
            }
        }
        tx.execute("INSERT INTO reports(reporter_id,target_id,reason,evidence,race_id,created_at) VALUES(?1,?2,?3,?4,?5,?6)",params![reporter,target,reason,json!(evidence).to_string(),race_id,now()]).map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(err)?;
        Ok(id)
    }
    pub fn moderate(
        &self,
        admin: &str,
        player: i64,
        action: &str,
        until: i64,
        reason: &str,
    ) -> Result<()> {
        if reason.trim().is_empty() || reason.len() > 2000 {
            return Err("moderation requires a reason".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        let sql = match action {
            "ban" => "UPDATE players SET banned_until=?1 WHERE id=?2",
            "mute" => "UPDATE players SET muted_until=?1 WHERE id=?2",
            "unban" => "UPDATE players SET banned_until=0 WHERE id=?2",
            "unmute" => "UPDATE players SET muted_until=0 WHERE id=?2",
            "kick" => "UPDATE players SET last_seen=last_seen WHERE id=?2",
            _ => return Err("unknown moderation action".into()),
        };
        if matches!(action, "ban" | "mute") && until <= now() {
            return Err("restriction must end in the future".into());
        }
        // Keep ?1 in every SQL statement so the parameter shape is consistent.
        let changed = if matches!(action, "ban" | "mute") {
            tx.execute(sql, params![until, player])
        } else {
            tx.execute(sql, params![rusqlite::types::Null, player])
        }
        .map_err(err)?;
        if changed == 0 {
            return Err("player not found".into());
        }
        audit(
            &tx,
            admin,
            action,
            &player.to_string(),
            &json!({"until":until,"reason":reason}),
        )?;
        tx.commit().map_err(err)
    }
    pub fn invalidate_race(&self, admin: &str, race: i64, reason: &str) -> Result<()> {
        if reason.trim().is_empty() || reason.len() > 2000 {
            return Err("invalidation requires a reason".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        if tx
            .execute("UPDATE races SET status='invalid' WHERE id=?1", [race])
            .map_err(err)?
            == 0
        {
            return Err("race not found".into());
        }
        audit(
            &tx,
            admin,
            "race.invalidate",
            &race.to_string(),
            &json!({"reason":reason}),
        )?;
        tx.commit().map_err(err)?;
        self.invalidate_ratings();
        Ok(())
    }
    pub fn review_report(&self, admin: &str, id: i64, status: &str, notes: &str) -> Result<()> {
        if !matches!(status, "open" | "reviewing" | "resolved" | "dismissed") || notes.len() > 4000
        {
            return Err("invalid report review".into());
        }
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        if tx
            .execute(
                "UPDATE reports SET status=?1,notes=?2,reviewed_at=?3 WHERE id=?4",
                params![status, notes, now(), id],
            )
            .map_err(err)?
            == 0
        {
            return Err("report not found".into());
        }
        audit(
            &tx,
            admin,
            "report.review",
            &id.to_string(),
            &json!({"status":status,"notes":notes}),
        )?;
        tx.commit().map_err(err)
    }
    pub fn admin_players(&self, search: &str, offset: u32) -> Result<Value> {
        let db = self.lock()?;
        let mut s=db.prepare("SELECT p.id,p.name,p.created_at,p.last_seen,p.banned_until,p.muted_until,(SELECT COUNT(*) FROM presence WHERE player_id=p.id),COALESCE((SELECT state FROM presence WHERE player_id=p.id ORDER BY seen DESC LIMIT 1),'offline') FROM players p WHERE p.name LIKE ?1 OR CAST(p.id AS TEXT)=?2 ORDER BY p.last_seen DESC,p.id LIMIT 100 OFFSET ?3").map_err(err)?;
        let rows=s.query_map(params![format!("%{}%",search.chars().take(64).collect::<String>()),search,offset.min(100000)],|r|Ok(json!({"player_id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"created_at":r.get::<_,i64>(2)?,"last_seen":r.get::<_,i64>(3)?,"banned_until":r.get::<_,i64>(4)?,"muted_until":r.get::<_,i64>(5)?,"connections":r.get::<_,u32>(6)?,"state":r.get::<_,String>(7)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        Ok(json!(rows))
    }
    pub fn admin_player(&self, id: i64) -> Result<Value> {
        let player = self.player(id)?;
        let db = self.lock()?;
        let mut s=db.prepare("SELECT name,changed_at FROM name_history WHERE player_id=?1 ORDER BY changed_at DESC,id DESC LIMIT 100").map_err(err)?;
        let history = s
            .query_map([id], |r| {
                Ok(json!({"name":r.get::<_,String>(0)?,"changed_at":r.get::<_,i64>(1)?}))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        drop(s);
        drop(db);
        Ok(
            json!({"player":player,"names":history,"stats":self.stats(id,0)?,"records":self.records(id)?,"races":self.races(Some(id),0)?}),
        )
    }
    pub fn races(&self, player: Option<i64>, offset: u32) -> Result<Value> {
        let db = self.lock()?;
        let mut s=db.prepare("SELECT id,mode,track,settings,ranked,started_at,status FROM races WHERE ?1 IS NULL OR id IN (SELECT race_id FROM race_players WHERE player_id=?1) ORDER BY id DESC LIMIT 100 OFFSET ?2").map_err(err)?;
        let rows=s.query_map(params![player,offset.min(100000)],|r|Ok(json!({"race_id":r.get::<_,i64>(0)?,"mode":r.get::<_,u8>(1)?,"track":r.get::<_,String>(2)?,"settings":r.get::<_,String>(3)?,"ranked":r.get::<_,bool>(4)?,"started_at":r.get::<_,i64>(5)?,"status":r.get::<_,String>(6)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        Ok(json!(rows))
    }
    pub fn admin_reports(&self, offset: u32) -> Result<Value> {
        let db = self.lock()?;
        let mut s=db.prepare("SELECT id,reporter_id,target_id,reason,evidence,race_id,created_at,status,notes,reviewed_at FROM reports ORDER BY id DESC LIMIT 50 OFFSET ?1").map_err(err)?;
        let rows=s.query_map([offset.min(100000)],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"reporter_id":r.get::<_,i64>(1)?,"target_id":r.get::<_,i64>(2)?,"reason":r.get::<_,String>(3)?,"evidence":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or(Value::Null),"race_id":r.get::<_,Option<i64>>(5)?,"created_at":r.get::<_,i64>(6)?,"status":r.get::<_,String>(7)?,"notes":r.get::<_,String>(8)?,"reviewed_at":r.get::<_,Option<i64>>(9)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        Ok(json!(rows))
    }
    pub fn admin_audit(&self, offset: u32) -> Result<Value> {
        let db = self.lock()?;
        let mut s=db.prepare("SELECT id,actor,action,target,details,created_at FROM audit ORDER BY id DESC LIMIT 100 OFFSET ?1").map_err(err)?;
        let rows=s.query_map([offset.min(100000)],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"actor":r.get::<_,String>(1)?,"action":r.get::<_,String>(2)?,"target":r.get::<_,String>(3)?,"details":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or(Value::Null),"created_at":r.get::<_,i64>(5)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        Ok(json!(rows))
    }
    pub fn dashboard(&self) -> Result<Value> {
        let db = self.lock()?;
        let scalar =
            |sql: &str| -> Result<i64> { db.query_row(sql, [], |r| r.get(0)).map_err(err) };
        let players = scalar("SELECT COUNT(*) FROM players")?;
        let online = scalar("SELECT COUNT(DISTINCT player_id) FROM presence")?;
        let daily: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM players WHERE last_seen>=?1",
                [now() - 86400],
                |r| r.get(0),
            )
            .map_err(err)?;
        let weekly: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM players WHERE last_seen>=?1",
                [now() - 7 * 86400],
                |r| r.get(0),
            )
            .map_err(err)?;
        let mut s = db
            .prepare("SELECT status,COUNT(*) FROM races GROUP BY status")
            .map_err(err)?;
        let races = s
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(err)?
            .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()
            .map_err(err)?;
        Ok(
            json!({"players":players,"online":online,"active_24h":daily,"active_7d":weekly,"races":races,"rejected_results":scalar("SELECT COUNT(*) FROM result_rejections")?,"open_reports":scalar("SELECT COUNT(*) FROM reports WHERE status IN ('open','reviewing')")?}),
        )
    }
    pub fn news(&self) -> Result<Value> {
        Ok(json!(self.news_entries(false)?))
    }
    pub fn save_news(
        &self,
        id: Option<i64>,
        title: &str,
        body: &str,
        published: bool,
    ) -> Result<Value> {
        let id = self.upsert_news("admin", id, title, body, published.then(now))?;
        Ok(json!({"id":id}))
    }
    pub fn report(
        &self,
        reporter: i64,
        target: i64,
        reason: &str,
        message: Option<i64>,
    ) -> Result<i64> {
        let messages = if let Some(message) = message {
            vec![message]
        } else {
            let db = self.lock()?;
            let mut s=db.prepare("SELECT id FROM messages WHERE sender_id=?1 AND (recipient_id=?2 OR (recipient_id IS NULL AND EXISTS(SELECT 1 FROM message_audience a WHERE a.message_id=messages.id AND a.player_id=?2))) ORDER BY id DESC LIMIT 20").map_err(err)?;
            let ids = s
                .query_map(params![target, reporter], |r| r.get(0))
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<i64>>>()
                .map_err(err)?;
            ids
        };
        self.file_report(reporter, target, reason, &messages, None)
    }
    pub fn admin_snapshot(&self, kind: &str, q: &str, id: Option<i64>) -> Result<Value> {
        match kind {
            "dashboard" => self.dashboard(),
            "players" => {
                if let Some(id) = id {
                    self.admin_player(id)
                } else {
                    self.admin_players(q, 0)
                }
            }
            "news" => Ok(json!(self.news_entries(true)?)),
            "reports" => {
                if let Some(id) = id {
                    self.report_detail(id)
                } else {
                    self.admin_reports(0)
                }
            }
            "races" => {
                if let Some(id) = id {
                    self.race_detail(id)
                } else {
                    self.races(None, 0)
                }
            }
            "audit" => self.admin_audit(0),
            _ => Err("unknown admin section".into()),
        }
    }
    pub fn admin_action(
        &self,
        action: &str,
        player_id: Option<i64>,
        id: Option<i64>,
        reason: &str,
        hours: u32,
    ) -> Result<Value> {
        match action {
            "ban" | "mute" | "unban" | "unmute" | "kick" => self.moderate(
                "admin",
                player_id.ok_or("player_id required")?,
                action,
                if hours == 0 {
                    i64::MAX
                } else {
                    now() + i64::from(hours.min(87600)) * 3600
                },
                reason,
            )?,
            "invalidate" | "invalidate_race" | "race.invalidate" => {
                self.invalidate_race("admin", id.ok_or("race id required")?, reason)?
            }
            "delete_news" | "news.delete" => {
                self.delete_news("admin", id.ok_or("news id required")?)?
            }
            "resolve" | "resolve_report" | "report.resolve" => {
                self.review_report("admin", id.ok_or("report id required")?, "resolved", reason)?
            }
            "dismiss" | "dismiss_report" | "report.dismiss" => self.review_report(
                "admin",
                id.ok_or("report id required")?,
                "dismissed",
                reason,
            )?,
            "review" | "review_report" | "report.review" => self.review_report(
                "admin",
                id.ok_or("report id required")?,
                "reviewing",
                reason,
            )?,
            _ => return Err("unknown admin action".into()),
        }
        Ok(json!({"ok":true}))
    }
    pub fn race_detail(&self, id: i64) -> Result<Value> {
        let db = self.lock()?;
        let mut race:Value=db.query_row("SELECT id,mode,track,settings,ranked,started_at,status FROM races WHERE id=?1",[id],|r|Ok(json!({"race_id":r.get::<_,i64>(0)?,"mode":r.get::<_,u8>(1)?,"track":r.get::<_,String>(2)?,"settings":r.get::<_,String>(3)?,"ranked":r.get::<_,bool>(4)?,"started_at":r.get::<_,i64>(5)?,"status":r.get::<_,String>(6)?}))).optional().map_err(err)?.ok_or("race not found")?;
        let mut s=db.prepare("SELECT rp.player_id,p.name,rp.position,rp.time_ms,rp.score,rp.finish_status,rp.best_lap_ms FROM race_players rp JOIN players p ON p.id=rp.player_id WHERE rp.race_id=?1 ORDER BY rp.position,rp.player_id").map_err(err)?;
        let racers=s.query_map([id],|r|Ok(json!({"player_id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"position":r.get::<_,Option<u32>>(2)?,"time_ms":r.get::<_,Option<i64>>(3)?,"score":r.get::<_,Option<i64>>(4)?,"status":r.get::<_,Option<String>>(5)?,"best_lap_ms":r.get::<_,Option<i64>>(6)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        let mut s=db.prepare("SELECT reporter_id,payload,reported_at FROM result_reports WHERE race_id=?1 ORDER BY reporter_id").map_err(err)?;
        let reports=s.query_map([id],|r|Ok(json!({"reporter_id":r.get::<_,i64>(0)?,"results":serde_json::from_str::<Value>(&r.get::<_,String>(1)?).unwrap_or(Value::Null),"reported_at":r.get::<_,i64>(2)?}))).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
        race["players"] = json!(racers);
        race["reports"] = json!(reports);
        Ok(race)
    }
    pub fn report_detail(&self, id: i64) -> Result<Value> {
        self.lock()?.query_row("SELECT id,reporter_id,target_id,reason,evidence,race_id,created_at,status,notes,reviewed_at FROM reports WHERE id=?1",[id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"reporter_id":r.get::<_,i64>(1)?,"target_id":r.get::<_,i64>(2)?,"reason":r.get::<_,String>(3)?,"evidence":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or(Value::Null),"race_id":r.get::<_,Option<i64>>(5)?,"created_at":r.get::<_,i64>(6)?,"status":r.get::<_,String>(7)?,"notes":r.get::<_,String>(8)?,"reviewed_at":r.get::<_,Option<i64>>(9)?}))).optional().map_err(err)?.ok_or_else(||"report not found".into())
    }
}
fn aggregate_stats(db: &Connection, id: i64, name: &str, mode: u8) -> Result<PlayerStats> {
    db.query_row("SELECT COUNT(*),COALESCE(SUM(CASE WHEN rp.position=1 AND rp.finish_status='finished' THEN 1 ELSE 0 END),0),COALESCE(SUM(CASE WHEN rp.position<>1 AND rp.finish_status='finished' THEN 1 ELSE 0 END),0),COALESCE(SUM(CASE WHEN rp.finish_status='dnf' THEN 1 ELSE 0 END),0),COALESCE(SUM(rp.time_ms),0),COALESCE(SUM(rp.score),0) FROM race_players rp JOIN races r ON r.id=rp.race_id WHERE rp.player_id=?1 AND r.status='accepted' AND r.ranked=1 AND (?2=0 OR r.mode=?2)",params![id,mode],|r|Ok(PlayerStats{player_id:id,name:name.into(),races:r.get(0)?,wins:r.get(1)?,losses:r.get(2)?,dnfs:r.get(3)?,total_time_ms:r.get::<_,i64>(4)? as u64,total_score:r.get::<_,i64>(5)? as u64,..PlayerStats::default()})).map_err(err)
}
fn audit(
    tx: &Transaction<'_>,
    actor: &str,
    action: &str,
    target: &str,
    details: &Value,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit(actor,action,target,details,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![actor, action, target, details.to_string(), now()],
    )
    .map_err(err)?;
    Ok(())
}
fn message_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,i64>(0)?,"sender_id":r.get::<_,i64>(1)?,"sender_name":r.get::<_,String>(2)?,"recipient_id":r.get::<_,Option<i64>>(3)?,"room":r.get::<_,String>(4)?,"body":r.get::<_,String>(5)?,"sent_at":r.get::<_,i64>(6)?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_collision_credentials_and_rename() {
        let s = Store::open(":memory:").unwrap();
        let a = s.identity("VeryLongName", None).unwrap();
        let b = s.identity("verylongname", None).unwrap();
        assert_eq!(a.name, "VeryLongName");
        assert_eq!(b.name, "verylongna_2");
        let token = a.credential.unwrap();
        assert_eq!(
            s.identity("ignored", Some(&token)).unwrap().player_id,
            a.player_id
        );
        assert!(s.identity("ignored", Some(&"0".repeat(64))).is_err());
        assert!(s.rename(a.player_id, &b.name).is_err());
        assert_eq!(
            s.rename(a.player_id, "ChosenName").unwrap().name,
            "ChosenName"
        );
        assert!(s.rename(a.player_id, "AnotherName").is_err());
        s.moderate("admin", a.player_id, "ban", now() + 300, "test")
            .unwrap();
        assert!(s.authenticate(&token).is_err());
        s.moderate("admin", a.player_id, "unban", 0, "test")
            .unwrap();
        assert!(s.authenticate(&token).is_ok());
    }
    #[test]
    fn consensus_deduplication_and_invalidation() {
        let s = Store::open(":memory:").unwrap();
        let a = s.identity("A", None).unwrap().player_id;
        let b = s.identity("B", None).unwrap().player_id;
        let race = s.race_start(1, "track", "laps=1", true, &[a, b]).unwrap();
        let results = vec![
            RaceResult {
                player_id: a,
                position: 1,
                time_ms: Some(1000),
                best_lap_ms: Some(1000),
                score: None,
                status: "finished".into(),
                car: Some(3),
            },
            RaceResult {
                player_id: b,
                position: 2,
                time_ms: Some(2000),
                best_lap_ms: Some(2000),
                score: None,
                status: "finished".into(),
                car: None,
            },
        ];
        assert!(s.submit_result(999, race, &results).is_err());
        assert_eq!(
            s.submit_result(a, race, &results).unwrap().status,
            "pending"
        );
        assert_eq!(
            s.submit_result(a, race, &results).unwrap().status,
            "pending"
        );
        assert_eq!(s.stats(a, 0).unwrap().races, 0);
        assert_eq!(
            s.submit_result(b, race, &results).unwrap().status,
            "accepted"
        );
        assert_eq!(
            s.submit_result(b, race, &results).unwrap().status,
            "accepted"
        );
        assert_eq!(s.stats(a, 0).unwrap().wins, 1);
        let (sa, sb) = (s.stats(a, 1).unwrap(), s.stats(b, 0).unwrap());
        assert_eq!((sa.rating, sa.rep, sa.opponent_rep, sa.opponent_rating), (1, 1016, 1000, 2));
        assert_eq!((sb.rating, sb.rep), (2, 984));
        assert_eq!(s.leaderboard(0, 10, 0).unwrap()[0].player_id, a);
        let board = s.track_leaderboard(1, "track").unwrap();
        assert_eq!(
            board.iter().map(|r| (r.name.as_str(), r.value, r.car)).collect::<Vec<_>>(),
            [("A", 1000, 3), ("B", 2000, 0)]
        );
        s.invalidate_race("admin", race, "invalid replay").unwrap();
        assert_eq!(s.stats(a, 0).unwrap().races, 0);
    }
    #[test]
    fn private_report_evidence_cannot_be_read_by_a_third_party() {
        let s = Store::open(":memory:").unwrap();
        let a = s.identity("A", None).unwrap().player_id;
        let b = s.identity("B", None).unwrap().player_id;
        let c = s.identity("C", None).unwrap().player_id;
        let msg = s.add_message(a, Some(b), "lobby", "private").unwrap();
        assert!(s.file_report(c, a, "complaint", &[msg], None).is_err());
        assert!(s.file_report(b, a, "complaint", &[msg], None).is_ok());
        assert_eq!(
            s.admin_reports(0).unwrap()[0]["evidence"][0]["context"][0]["body"],
            "private"
        );
    }
}
