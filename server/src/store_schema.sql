CREATE TABLE players (
 id INTEGER PRIMARY KEY,
 name TEXT NOT NULL COLLATE NOCASE UNIQUE,
 credential_hash TEXT NOT NULL UNIQUE,
 created_at INTEGER NOT NULL,
 last_seen INTEGER NOT NULL,
 renamed_at INTEGER NOT NULL DEFAULT 0,
 banned_until INTEGER NOT NULL DEFAULT 0,
 muted_until INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE name_history(id INTEGER PRIMARY KEY,player_id INTEGER NOT NULL REFERENCES players(id),name TEXT NOT NULL,changed_at INTEGER NOT NULL);
CREATE TABLE presence(session TEXT PRIMARY KEY,player_id INTEGER NOT NULL REFERENCES players(id),state TEXT NOT NULL,since INTEGER NOT NULL,seen INTEGER NOT NULL);
CREATE INDEX presence_player ON presence(player_id);
CREATE TABLE news(id INTEGER PRIMARY KEY,title TEXT NOT NULL,body TEXT NOT NULL,published_at INTEGER,updated_at INTEGER NOT NULL);
CREATE TABLE races(id INTEGER PRIMARY KEY,mode INTEGER NOT NULL,track TEXT NOT NULL,settings TEXT NOT NULL,ranked INTEGER NOT NULL,started_at INTEGER NOT NULL,status TEXT NOT NULL);
CREATE TABLE race_players(race_id INTEGER NOT NULL REFERENCES races(id),player_id INTEGER NOT NULL REFERENCES players(id),position INTEGER,time_ms INTEGER,score INTEGER,finish_status TEXT,PRIMARY KEY(race_id,player_id));
CREATE INDEX race_players_player ON race_players(player_id);
CREATE TABLE result_reports(race_id INTEGER NOT NULL REFERENCES races(id),reporter_id INTEGER NOT NULL REFERENCES players(id),payload TEXT NOT NULL,reported_at INTEGER NOT NULL,PRIMARY KEY(race_id,reporter_id));
CREATE TABLE messages(id INTEGER PRIMARY KEY,sender_id INTEGER NOT NULL REFERENCES players(id),sender_name TEXT NOT NULL,recipient_id INTEGER REFERENCES players(id),room TEXT NOT NULL,body TEXT NOT NULL,sent_at INTEGER NOT NULL);
CREATE INDEX messages_context ON messages(room,sent_at);
CREATE INDEX messages_time ON messages(sent_at);
CREATE TABLE reports(id INTEGER PRIMARY KEY,reporter_id INTEGER NOT NULL REFERENCES players(id),target_id INTEGER NOT NULL REFERENCES players(id),reason TEXT NOT NULL,evidence TEXT NOT NULL,race_id INTEGER REFERENCES races(id),created_at INTEGER NOT NULL,status TEXT NOT NULL DEFAULT 'open',notes TEXT NOT NULL DEFAULT '',reviewed_at INTEGER);
CREATE INDEX reports_reporter ON reports(reporter_id,created_at);
CREATE TABLE audit(id INTEGER PRIMARY KEY,actor TEXT NOT NULL,action TEXT NOT NULL,target TEXT NOT NULL,details TEXT NOT NULL,created_at INTEGER NOT NULL);
PRAGMA user_version=1;
