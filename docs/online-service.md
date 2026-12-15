# Persistent Online service

`nfsu1-server` keeps Online accounts, race results, news and moderation data in
SQLite (`server/src/store.rs`, WAL with `synchronous=NORMAL`: a power loss
can drop the last few commits but cannot corrupt the database). The lobby
state machine runs on its own thread (`server/src/lobby_thread.rs`), so its
database writes never block the async runtime; other database work uses the
blocking thread pool. The lobby protocol itself is described in
[online-protocol.md](online-protocol.md).

## Configuration

| Setting | Default | Purpose |
| --- | --- | --- |
| `--database PATH` / `NFSU1_DB` | `work/online.sqlite` | Database file. Its directory must be writable for WAL files. |
| `NFSU1_ADMIN_TOKEN` | unset | Admin token, 32–256 printable ASCII characters without spaces. Enables `/admin`. |
| `NFSU1_CLIENT_IP_HEADER` | unset | Header with the client address set by a trusted reverse proxy, such as `x-forwarded-for` (only its last entry is used). |

A configured but invalid token stops startup. Without one (or when empty),
`/admin` and `/api/admin/*` answer `503`. Set `NFSU1_CLIENT_IP_HEADER` only
when the server is reachable solely through that proxy; otherwise clients could
choose their own address. Schema migrations run on startup; a database from
a newer server is refused. Startup clears transient presence and marks races
that were awaiting reports as `incomplete`. `--check` never opens the database.
Backups are an operator task; copy the database with SQLite's backup API or
while the server is stopped.

## Identity

Each save profile has a companion file, `nfsu1/.online/<profile>.json`, holding
the player ID, Online name and a 64-hex credential. The server stores only the
credential's SHA-256. The game cannot list or open `.online` through its
`/save` mount. Importing a profile replaces its companion only when the import
carries one, so importing a shared save keeps the local credential. A full
save export includes the companion; a sharing export omits it. Transferring
saves therefore needs no login.

Online names are separate from career profile names. They are unique without
regard to case, 1–12 characters of `A–Z a–z 0–9 _ -`. Collisions on creation
receive a stable `_2`, `_3`, … suffix within 12 characters. A player may rename
once per 24 hours; history is kept for administrators.

The browser sends `{t:'identity',credential,profile,seq}` on `/lan`. The
server echoes `seq` in `{t:'identity',seq,player_id,name}` or
`{t:'identity',seq,error,code}`, and the browser accepts only the reply to its
current attempt. Traffic to the Online host (`10.77.0.1`) is held while an
attempt is pending and dropped after a failure. LAN traffic is never held, and
the socket stays open; the next Online attempt retries after a 5–60 s backoff.
A failed identity message also signs the socket out of any player it held.
The credential never enters guest memory. The server ignores lobby traffic
from unauthenticated addresses, uses the server-assigned name for `acct`,
`auth` and `pers`, and allows one connection per player.

Identity errors, on `/lan` and the HTTP API alike, carry a `code`:
`invalid_credential` (no account has this credential, for example after a
database reset), `restricted` (banned), `throttled` or `unavailable`. For
`invalid_credential` only, Saves offers **Reset Online identity**: it deletes
the companion file, and the next connection creates a new account. Results
stay with the old account. A ban is never resettable this way.

## Results and statistics

`gsta` records a race when the room is a global `{A-H}.` lobby, the track and
lap settings are valid and every participant is authenticated. `+ses` then
carries a random `AUTH` and decimal `WHEN`. Other races still start but are not
recorded, and their reports are rejected.

Each participant's native `rank` report must match the issued nonce, time,
mode, track, direction, laps and seating. DNF rows get no time or score and a
tail position ordered by player ID. Results are accepted only when every
participant submits an identical scoreboard; differing reports mark the race
`disputed`. A participant who disconnects without reporting, or whose report
is rejected, makes the race `incomplete`. Reporting and then leaving does not.
The server always answers `rank` with
`STATUS=accepted|pending|disputed|incomplete|rejected`; repeating an accepted
report returns the race's current status and changes nothing. Rejections are
logged for 30 days.

Accepted ranked races (A–D lobbies) feed wins, losses, DNFs, records and best
laps. Lobby `+usr`/`+who` stats and `snap` leaderboards (indices 1–5) use
these values, in the 35-field layout of the public nfsuserver.

REP is an Elo score per mode (`server/src/ratings.rs`), with all modes
together as a fifth scope. Everyone starts at 1000. Each pair of players in a
race is one game won by the better position (two DNFs draw), with K = 32
divided by the number of opponents, so a race moves REP about as much as one
head-to-head game. Scores are replayed from the accepted ranked races, so
invalidating a race corrects everyone's REP. Leaderboards order players by
REP, then races, then account age, leaving out banned players; Rating is the
position there (0 when unranked). OppsREP is the mean pre-race REP of the
opponents faced; OppsRating is the mean current Rating of those opponents.
Lobby stats are refreshed for every connected player when a race is accepted
or an administrator bans, unbans or invalidates.

`snap` indices 6–35 are per-track top-ten boards, numbered as in the public
nfsuserver: 6–13 circuits 1001–1008, 14–21 sprints 1102–1109, 22–27 drags
1201, 1202, 1206, 1207, 1210 and 1214, and 28–35 drift tracks 1301–1308.
Each player's best accepted ranked result appears once, as
`S=value,direction,car` in hex: the best lap in milliseconds (total time when
no lap was reported), or the drift score for drift tracks.

## Chat and moderation

Ordinary room and private chat is stored for seven days with the IDs of
authenticated recipients, so reports can only cite messages the reporter saw.
Challenge invitations and refusals are relayed without being stored. Messages
that cannot be stored, including those from muted players, are not relayed;
the sender gets a notice from `Server`. Kick and ban disconnect the player.

## Sign-in limits

Failed sign-ins are limited per client address (IPv6 per /64) over a
15-minute window, counting distinct wrong secrets so a browser retrying one
stale credential does not lock out others sharing its address:

- Admin token: 5 per client and 30 across all clients, then `429` for every
  admin request until the window ends.
- Player credential (`identity`, Bearer endpoints and the `/lan` identity
  message): 10 per client. Restricted accounts are refused without counting.

Successful sign-ins do not reset the count. Limits are in memory and reset on
restart. New identities are limited to 60 per minute per client.

## HTTP API

Player endpoints use `Authorization: Bearer <credential>`. Mutating requests
reject a cross-origin `Origin`. Errors are `{"error": "..."}`, plus `code` for
sign-in failures. Refused requests answer `400` with the reason; database
faults answer `500` with a generic message and are logged.

| Method and path | Body or query | Result |
| --- | --- | --- |
| `POST /api/online/identity` | `{name, credential?}` | `{player_id, name, credential?}`; credential only on creation (60/min per IP) |
| `POST /api/online/rename` | `{name}` | Player |
| `GET /api/online/news` | | Published news |
| `GET /api/online/leaderboard` | `mode=0..4&offset` | Up to 50 ranked players |
| `GET /api/online/stats` | `mode=0..4` | Player statistics |
| `GET /api/online/records` | | Best time, score and lap per track and settings |
| `POST /api/online/report` | `{target_name, reason, message_id?}` | `{id}`; recent visible chat is attached |

Modes: `0` all, `1` Circuit, `2` Sprint, `3` Drag, `4` Drift.

`/admin` is a self-contained page (`server/src/admin.html`) that keeps the
token in memory only. It uses `GET /api/admin/{dashboard|players|reports|races|news|audit}`,
`GET /api/admin/{players|reports|races}/{id}`, `POST /api/admin/news` and
`POST /api/admin/action` (`kick`, `mute`, `unmute`, `ban`, `unban`,
`invalidate_race`, `resolve_report`, `dismiss_report`, `review_report`,
`delete_news`). Every change is written to the audit log.
