# NFSU1 Online lobby protocol (reference)

Evidence: HarpyWar/3PriedeZ [nfsuserver](https://github.com/HarpyWar/nfsuserver)
(`nfsuserver.cpp`, `server.cpp`, `objects.cpp`) and local analysis of PC
`Speed.exe` 1.4. This documents the guest-visible protocol implemented by the
browser lobby stand-in in `server/src/online.rs`.

## Guest-visible transport

| Port | Role |
| --- | --- |
| TCP 10900 | Redirector → `@dir` with lobby `ADDR`/`PORT=10901` |
| TCP 10901 | Lobby (auth, rooms, challenges) |
| TCP 10980 | Reporter (nfsuserver binds; accept thread often disabled) |
| TCP/UDP 10800 | Client reporter / LAN find-server |
| UDP 3658 | Race host P2P (after `+ses`; not lobby TCP) |

Virtual LAN maps `ps2nfs04.ea.com` → `10.77.0.1`.

These are game-protocol ports inside the virtual network. The local service
exposes HTTP and a `/lan` WebSocket; it does not bind a host socket for each row.
Race peer traffic remains separate from the lobby protocol.

## Dirtysock frame

12-byte header + payload (nfsuserver `MakeCommand`):

| Offset | Meaning |
| --- | --- |
| 0..3 | Command name (ASCII, e.g. `gcre`, `move`, `+usr`) |
| 4..7 | Error / qualifier (zeros on success; e.g. `room`+`room` → `roomroom`, `gsta`+`nepl` → `gstanepl`) |
| 8..11 | Total length including header (big-endian) |
| 12.. | Params: `KEY=value` fields separated by `0x09`, last terminated `0x00` |

Client bodies often also use `0x0A` between fields. nfsuserver often reads the
first free-form name at **byte 17** (12-byte header + 5).

## Rooms

Global rooms are named `{A-H}.{label}` (`roomIds = "ABCDEFGH"`):

| Prefix | Mode |
| --- | --- |
| A–D | Ranked Circuit / Sprint / Drift / Drag |
| E–H | Unranked Circuit / Sprint / Drift / Drag |

Default label is `Main Lobby` → `A.Main Lobby` … `H.Main Lobby`. The client
filters by first letter for the mode screen. Custom `room` names are whatever the client sends (often
already prefixed).

Main lobbies allow 128 users each; user-created rooms allow 16. Creation and
listing fields advertise the same enforced capacity. A full room returns
`movefull`, preserving the user's previous room and race membership. These
limits are independent of race size and the relay's overall player cap.

`+rom` list fields (7): `I` `N` `H` `F=CK` `T=<count>` `L=<capacity>` `P=0`.

## Login path (10901)

The browser's Online entry uses the active local profile name for the account
and persona. EA account selection, password entry, persona selection and legacy
terms screens are skipped; the local server needs no EA credentials. The
entry opens Online car selection, then the game's connection and lobby protocol
run normally. The discarded account-login connection is unnecessary: the
original persona screen closes it before opening car selection too.

Typical order: `addr`/`skey` → `acct` → `auth` → `cper`/`pers` → `news` →
`auxi` (car blob at +17) → `sele` → `user` → `+rom` list.

`sele` reply: `GAMES=1 ROOMS=1 USERS=1 MESGS=1 RANKS=0 MORE=1 SLOTS=36`.

## Entering a room

**Client →** `move` with room name at +17.

Room names are Dirtysock strings: `TagFieldSetString` (`0x667950` in PC 1.4)
quotes names containing spaces and percent-escapes reserved characters. For
example, the client sends `NAME="A.Main Lobby"` even though the server stores
`A.Main Lobby`. Remove enclosing quotes before creation or lookup; comparing
the quoted wire value against the stored name returns the leave-room ack
(`IDENT=0`) and omits the local roster. A subsequent `gcre` then has no room
membership and cannot complete. Keep nested challenge TEXT/PARAMS escaping
intact, and preserve percent escapes in stored names so reserved characters
remain safe when names are sent back in fields.

**Server (RoomClass::AddUser)** → in order:

1. `move` — `IDENT` `NAME` `COUNT` (count *before* add) `FLAGS=C`
2. `+who` — 11 fields (`I` `N` `M` `F` `A` `S` `X` `R` `RI` `RF` `RT`)
3. Broadcast `+usr` (RefreshUser) — `F=H` `P=211` `T=2` …
4. Existing games: each `+agm` (SendInfoToUser)
5. `+usr` for every member (ListToUser)

`S=` is `GetPlayerStat(persona)` (hex CSV) or empty.

**Create room** (`room`): `room` ack → `+who` → AddUser (above) → `+msg` →
broadcast `+rom` (8 fields, `F=CH`) → host `+usr` with `F=HU` `P=223` `T=1`.

## Challenges (Created Games)

Stock server **never** invents a challenge. The PC client builds one after the
FE path:

1. Head-to-Head player list (NAME / CAR / CONNECTION)
2. `FENG_SELECT` → action pop-up → **Send Challenge** → settings overlay
3. Client sends **`gcre`**

`Speed.exe` format string:

```text
NAME=%s ROOM=%s MAXSIZE=%d MINSIZE=2 SYSFLAGS=%d PARAMS=%s
```

`PARAMS` body (≤300): URL-encoded `TRACK=%d\nDIR=%d\nLAPS=%d\nMYIP=%d`
(on the wire: `TRACK%3d1003%0aDIR%3d0%0a…`). Race type is the **room letter**
(A–H); Challenge Settings only picks track/laps/dir. Empty `PARAMS` gets a
room-letter URL-encoded default.

Server parse (nfsuserver): name @+17, then room, max, min, sysflags, params
(positional after fixed key widths / separators).

Then server: `GameClass::AddUser` (`gjoi` to creator) → `gcre` ack (14+ fields)
→ RefreshUser → broadcast `+agm`.

Challenge invite `mesg` (Speed.exe): `PRIV=` `ATTR=` `TEXT=`. `GAME=` and
`PARAMS=` are **inside TEXT**, escaped again by TagFieldSetString. `ATTR` is
a Dirtysock flag string: `E0` for an invite (bits `0x08000020`), `E1` for a
refusal. The `%f` in `PRIV=%s ATTR=%f TEXT=%s` formats flags, not a float.

Forward to the target as `+msg` with `F=<ATTR plus P>` (private), `N=<sender>`
and `T=<original escaped TEXT>`. Keep the escaping intact: the client first
decodes `T`, parses `GAME` and `PARAMS` from it, then decodes `PARAMS` again.
Example wire `T=GAME%3d7%0aPARAMS%3dTRACK%253d1003%250a…`.
Do not echo invites/refusals back to the sender. Ordinary private chat keeps
its sender echo. Forcing `F=EP5` loses the invite bit and displays the control
text as purple chat; top-level `ATTR`/`GAME`/`PARAMS` in `+msg` are not read.

Other game cmds: `gjoi` / `gget` / `glea` / `gdel` / `gsta` (or `gstanepl` if
`count < min`). `gsta` success → `StartGame` → per-player `+ses` (adds `SEED`,
`SELF`) + broadcast `+agm`. Race UDP 3658 follows.

`+agm` / `gcre` / `gjoi` core fields: `IDENT` `WHEN` `NAME` `HOST` `PARAMS`
`ROOM` `MAXSIZE` `MINSIZE` `COUNT` `USERFLAGS` `SYSFLAGS` plus
`OPIDn` / `OPPOn` / `ADDRn` per seated player.

## Keepalive

Server sends 12-byte `~png` after ~30s idle; client `~png` resets idle. No
payload reply required.

## What is *not* a lobby API

| Symptom | Cause |
| --- | --- |
| Enter / Next does nothing in room; `EVENT_HANDLER` on HUD | FE / input (`EventHandlerSlotPool` in `Speed.exe`). Action pop-up never runs → **no `gcre`**. Not fixed by extra lobby packets. |
| Empty challenge list | Normal until a client sends `gcre` (or a deliberate server-side seed). |
| Race after `+ses` | UDP 3658 P2P between peers, separate from 10901. |

Language help for the player list: pad to move highlight, **pad right** toggles
Created Games List, **Select** opens the action pop-up for the highlighted
player (`ONLINE_SEND_CHALLENGE`, etc.).

## Native race reports

Race results use the lobby's **`rank` command**, rather than a separate HTTP
score submission or the virtual reporter port. PC 1.4 serializes the race in
`0x43c300`, encodes it with Base64 at `0x5ab2b0`, and submits it through
`0x54b4e0`. The handwritten decoder is `server/src/reporter.rs`; no generated
game code is part of that module. Validation, consensus and storage are
described in [online-service.md](online-service.md).

The server supplies a fresh `AUTH` nonce and `WHEN` timestamp in `+ses`.
The native client keeps those fields and submits them with `REPT` (the local
persona), `NAME0` through `NAME3` (the `OPPO` seating order), and `RESU`.
`AUTH` must fit the native 64-byte string buffer, including its terminator.
`WHEN` accepts a decimal Unix timestamp or the legacy date format; the native
report serializes it as a decimal timestamp.

`RESU` is standard Base64 of a byte-aligned, big-endian binary payload:

| Offset | Meaning |
| --- | --- |
| 0 | Participant count (2–4) |
| 1 | Mode: 0 Circuit, 1 Sprint, 2 Drag, 3 Drift |
| 2 | Reporting participant's index |
| 3–4 | Track ID |
| 5 | Direction |
| 6 | Lap setting |
| 7 onward | One `58 + 8 × laps` byte block per participant |

Within a participant block, index is at 0, position at 2, finish mark at 3,
total time at 8, best lap at 12, total drift score at `44 + 4 × laps`, and
car model at `54 + 8 × laps`. Times are big-endian IEEE 754 floats in seconds;
scores are unsigned big-endian integers. Finish mark 1 denotes a finished
race. Other fields contain telemetry and per-lap data and must not be treated
as independently authenticated results.

The report must match the authenticated connection, server-issued nonce,
timestamp, participant seating and race settings. A parsed payload alone is
not grounds for accepting a record. The server retains participant reports
and only accepts an agreed scoreboard; retries must not apply results twice.
Current tests cover the decoder and server rules, not a completed two-browser
race. Real native reporting and agreement still require gameplay validation.

Public reference for the packet layout and 35-field player statistics:
[nfsuserver.cpp](https://github.com/HarpyWar/nfsuserver/blob/5963cd87c4fbc782c713e19c52258d00e0e492f0/nfsuserver/nfsuserver.cpp#L7998)
and [server.cpp](https://github.com/HarpyWar/nfsuserver/blob/5963cd87c4fbc782c713e19c52258d00e0e492f0/nfsuserver/server.cpp#L1076).
