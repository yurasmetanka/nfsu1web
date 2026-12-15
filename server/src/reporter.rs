//! Decode the game's native `rank` result report, not a browser-invented score.
//!
//! Wire layout verified against the PC 1.4 result serializer (0x43c300),
//! MSB-first packer (0x548840), Base64 encoder (0x5ab2b0), and lobby sender
//! (0x54b4e0). Public protocol reference: HarpyWar/nfsuserver, commit
//! 5963cd87c4fbc782c713e19c52258d00e0e492f0, nfsuserver.cpp:7998-8085.
//! Parsing establishes structure and plausible values only. The caller must
//! authenticate the reporter, match the server-issued race nonce/settings and
//! participants, then obtain agreement from the other participants.

use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct RankReport {
    pub auth: String,
    pub when: u64,
    pub reporter: String,
    /// Native modes: 0 circuit, 1 sprint, 2 drag, 3 drift.
    pub mode: u8,
    pub track: u16,
    pub direction: u8,
    pub laps: u8,
    /// Decoded for completeness; seating is checked by name instead.
    #[allow(dead_code)]
    pub local_index: u8,
    pub results: Vec<NativeResult>,
}

#[derive(Debug, Clone)]
pub struct NativeResult {
    pub index: u8,
    pub name: String,
    #[allow(dead_code)]
    pub car: u8,
    pub position: u8,
    /// Already folded into `dnf`.
    #[allow(dead_code)]
    pub finish_mark: u8,
    pub time_ms: Option<u64>,
    pub best_lap_ms: Option<u64>,
    pub score: Option<u64>,
    pub dnf: bool,
}

/// Dirtysock's string escaping is percent encoding, not form encoding: `+`
/// is a literal Base64 character and must never be converted into a space.
fn tag_value(value: &str) -> Result<String, &'static str> {
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| "invalid report encoding")
}

fn required(fields: &HashMap<String, String>, key: &str) -> Result<String, &'static str> {
    tag_value(fields.get(key).ok_or("missing result field")?)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    // Only called after checking the exact overall payload size.
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn milliseconds(bytes: &[u8], offset: usize) -> Result<Option<u64>, &'static str> {
    let seconds = f32::from_bits(u32_at(bytes, offset));
    if !seconds.is_finite() || !(0.0..=21_600.0).contains(&seconds) {
        return Err("invalid race time");
    }
    Ok((seconds > 0.0).then(|| (f64::from(seconds) * 1000.0).round() as u64))
}

pub fn parse_rank(fields: &HashMap<String, String>) -> Result<RankReport, &'static str> {
    let auth = required(fields, "AUTH")?;
    if auth.is_empty() || auth.len() > 64 || !auth.is_ascii() {
        return Err("invalid race authentication");
    }
    let when = required(fields, "WHEN")?
        .parse()
        .map_err(|_| "invalid race timestamp")?;
    let reporter = required(fields, "REPT")?;
    let encoded = required(fields, "RESU")?;
    if encoded.len() > 2048 {
        return Err("result payload too large");
    }
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| "invalid result Base64")?;
    if bytes.len() < 7 {
        return Err("truncated result header");
    }
    let count = bytes[0] as usize;
    let mode = bytes[1];
    let local_index = bytes[2];
    let track = u16::from_be_bytes([bytes[3], bytes[4]]);
    let direction = bytes[5];
    let laps = bytes[6];
    if !(2..=4).contains(&count) || mode > 3 || local_index >= 4 || direction > 1 || laps > 10 {
        return Err("invalid race header");
    }
    let block_size = 58 + 8 * laps as usize;
    if bytes.len() != 7 + count * block_size {
        return Err("invalid result payload size");
    }
    let mut indices = HashSet::new();
    let mut names = HashSet::new();
    let mut results = Vec::with_capacity(count);
    for i in 0..count {
        let block = &bytes[7 + i * block_size..7 + (i + 1) * block_size];
        let index = block[0];
        if index >= 4 || !indices.insert(index) {
            return Err("duplicate or invalid participant index");
        }
        let name = required(fields, &format!("NAME{index}"))?;
        if name.is_empty()
            || name.len() > 12
            || !name.is_ascii()
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err("invalid participant name");
        }
        let position = block[2];
        let finish_mark = block[3];
        let dnf = finish_mark != 1;
        let time_ms = milliseconds(block, 8)?;
        let best_lap_ms = milliseconds(block, 12)?;
        if !dnf && (position == 0 || position as usize > count || time_ms.is_none()) {
            return Err("invalid finished result");
        }
        if let (Some(best), Some(total)) = (best_lap_ms, time_ms) {
            if best > total + 2 {
                return Err("best lap exceeds total time");
            }
        }
        results.push(NativeResult {
            index,
            name,
            car: block[54 + 8 * laps as usize],
            position,
            finish_mark,
            time_ms,
            best_lap_ms,
            score: (mode == 3).then(|| u32_at(block, 44 + 4 * laps as usize) as u64),
            dnf,
        });
    }
    let local = results
        .iter()
        .find(|r| r.index == local_index)
        .ok_or("missing reporter result")?;
    if !local.name.eq_ignore_ascii_case(&reporter) {
        return Err("reporter does not match participant index");
    }
    Ok(RankReport {
        auth,
        when,
        reporter,
        mode,
        track,
        direction,
        laps,
        local_index,
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(mode: u8, laps: u8) -> HashMap<String, String> {
        let block_size = 58 + 8 * laps as usize;
        let mut bytes = vec![0; 7 + 2 * block_size];
        bytes[..7].copy_from_slice(&[2, mode, 0, 0x03, 0xe9, 0, laps]);
        for i in 0..2 {
            let block = &mut bytes[7 + i * block_size..7 + (i + 1) * block_size];
            block[0] = i as u8;
            block[2] = i as u8 + 1;
            block[3] = 1;
            block[8..12].copy_from_slice(&(100.25f32 + i as f32).to_bits().to_be_bytes());
            block[12..16].copy_from_slice(&30.5f32.to_bits().to_be_bytes());
            block[44 + 4 * laps as usize..48 + 4 * laps as usize]
                .copy_from_slice(&123456u32.to_be_bytes());
            block[54 + 8 * laps as usize] = 7;
        }
        HashMap::from([
            ("AUTH".into(), "server-race-nonce".into()),
            ("WHEN".into(), "1794300000".into()),
            ("REPT".into(), "Racer".into()),
            ("NAME0".into(), "Racer".into()),
            ("NAME1".into(), "Racer_2".into()),
            ("RESU".into(), STANDARD.encode(bytes)),
        ])
    }

    #[test]
    fn native_scoreboard_offsets_and_units() {
        for laps in [0, 1, 3, 10] {
            let r = parse_rank(&fields(3, laps)).unwrap();
            assert_eq!((r.track, r.laps, r.mode), (1001, laps, 3));
            assert_eq!(r.results[0].time_ms, Some(100250));
            assert_eq!(r.results[0].best_lap_ms, Some(30500));
            assert_eq!(r.results[0].score, Some(123456));
            assert_eq!((r.results[1].position, r.results[1].car), (2, 7));
        }
    }

    #[test]
    fn malformed_or_forged_report_is_rejected() {
        let mut f = fields(0, 3);
        f.insert("REPT".into(), "SomeoneElse".into());
        assert!(parse_rank(&f).is_err());
        f.insert("REPT".into(), "Racer".into());
        let encoded = f["RESU"].clone();
        let mut bytes = STANDARD.decode(&encoded).unwrap();
        bytes[7 + 8..7 + 12].copy_from_slice(&f32::NAN.to_bits().to_be_bytes());
        f.insert("RESU".into(), STANDARD.encode(&bytes));
        assert!(parse_rank(&f).is_err());
        f.insert("RESU".into(), encoded[..encoded.len() - 4].into());
        assert!(parse_rank(&f).is_err());
    }

    #[test]
    fn dirtysock_base64_keeps_literal_plus() {
        assert_eq!(tag_value("\"a+b%2fc%3d\"").unwrap(), "a+b/c=");
    }
}
