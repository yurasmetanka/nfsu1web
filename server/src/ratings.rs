//! REP: an Elo score per race mode, replayed from accepted ranked races.
//!
//! Scope 0 covers every mode; scopes 1–4 are Circuit, Sprint, Drag and Drift.
//! In a race of n players each pair is one game: the better finishing
//! position wins, and two DNFs draw. A player's change is K/(n−1) times the
//! sum of (result − expectation) over their opponents, so a race moves the
//! score about as much as one head-to-head game whatever its size.
use std::collections::HashMap;

pub const START_REP: f64 = 1000.0;
const K: f64 = 32.0;
pub const SCOPES: usize = 5;

/// One participant of an accepted race, in finishing order or not.
#[derive(Debug, Clone)]
pub struct Finisher {
    pub player_id: i64,
    pub position: u32,
    pub dnf: bool,
}

#[derive(Debug, Clone)]
pub struct RaceRecord {
    pub mode: u8,
    pub players: Vec<Finisher>,
}

#[derive(Debug, Clone, Default)]
pub struct Standing {
    pub rep: f64,
    pub races: u32,
    /// Sum over races of the opponents' mean REP before the race.
    opponent_rep_sum: f64,
    /// How often each opponent was faced, for the opponents' mean Rating.
    pub opponents: HashMap<i64, u32>,
}

impl Standing {
    pub fn opponent_rep(&self) -> f64 {
        if self.races == 0 {
            0.0
        } else {
            self.opponent_rep_sum / f64::from(self.races)
        }
    }
}

#[derive(Debug, Default)]
pub struct RatingTable {
    pub scopes: [HashMap<i64, Standing>; SCOPES],
}

impl RatingTable {
    /// Races must be in the order they were run.
    pub fn replay(races: &[RaceRecord]) -> Self {
        let mut table = Self::default();
        for race in races.iter().filter(|r| r.players.len() >= 2) {
            table.apply(0, race);
            if (1..SCOPES as u8).contains(&race.mode) {
                table.apply(usize::from(race.mode), race);
            }
        }
        table
    }

    fn apply(&mut self, scope: usize, race: &RaceRecord) {
        let standings = &mut self.scopes[scope];
        let before: Vec<f64> = race
            .players
            .iter()
            .map(|p| standings.get(&p.player_id).map_or(START_REP, |s| s.rep))
            .collect();
        let others = (race.players.len() - 1) as f64;
        for (i, me) in race.players.iter().enumerate() {
            let mut delta = 0.0;
            let mut opponent_rep = 0.0;
            for (j, them) in race.players.iter().enumerate().filter(|(j, _)| *j != i) {
                let expected = 1.0 / (1.0 + 10f64.powf((before[j] - before[i]) / 400.0));
                delta += outcome(me, them) - expected;
                opponent_rep += before[j];
            }
            let entry = standings.entry(me.player_id).or_insert_with(|| Standing {
                rep: START_REP,
                ..Standing::default()
            });
            entry.rep = before[i] + K * delta / others;
            entry.races += 1;
            entry.opponent_rep_sum += opponent_rep / others;
            for them in race.players.iter().filter(|p| p.player_id != me.player_id) {
                *entry.opponents.entry(them.player_id).or_default() += 1;
            }
        }
    }
}

fn outcome(me: &Finisher, them: &Finisher) -> f64 {
    match (me.dnf, them.dnf) {
        (true, true) => 0.5,
        _ if me.position < them.position => 1.0,
        _ => 0.0,
    }
}

/// Integer form sent to the game and API; REP never goes below zero.
pub fn whole(value: f64) -> u32 {
    value.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn race(mode: u8, order: &[i64]) -> RaceRecord {
        RaceRecord {
            mode,
            players: order
                .iter()
                .enumerate()
                .map(|(i, &player_id)| Finisher { player_id, position: i as u32 + 1, dnf: false })
                .collect(),
        }
    }

    #[test]
    fn winner_gains_what_loser_loses_and_scopes_stay_separate() {
        let table = RatingTable::replay(&[race(1, &[1, 2]), race(4, &[2, 1])]);
        let circuit = &table.scopes[1];
        assert_eq!(whole(circuit[&1].rep), 1016);
        assert_eq!(whole(circuit[&2].rep), 984);
        assert!(!table.scopes[4].is_empty() && table.scopes[2].is_empty());
        // Overall: an upset win by the lower-rated player gains more than 16.
        let all = &table.scopes[0];
        assert_eq!(all[&1].races, 2);
        assert!(all[&2].rep > 1000.0 && (all[&1].rep + all[&2].rep - 2000.0).abs() < 1e-9);
        assert_eq!(whole(all[&2].opponent_rep()), 1008);
    }

    #[test]
    fn four_player_race_and_double_dnf_draw() {
        let mut r = race(2, &[1, 2, 3, 4]);
        r.players[2].dnf = true;
        r.players[3].dnf = true;
        let table = RatingTable::replay(&[r]);
        let s = &table.scopes[2];
        // Each pair is one game scaled by 1/3: 3 wins → +16, 3 losses → −16.
        assert_eq!(whole(s[&1].rep), 1016);
        assert_eq!(whole(s[&4].rep), whole(s[&3].rep));
        assert_eq!(s[&1].opponents.len(), 3);
    }
}
