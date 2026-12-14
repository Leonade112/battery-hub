//! Lightweight battery percentage smoother & plain-text persistence cache.
//!
//! Zero external crates (no serde/JSON): persists ~40 bytes per mouse in `battery_cache.txt`.
//! Replicates the anti-inflation behavior of Pulsar Bibimbap (`batteryOptimize`):
//! - Charging terminal-voltage spikes never jump immediately (capped at +0.028%/s = +1.68%/min).
//! - Unplugged post-charge float voltage never rises while discharging ("只跌不涨").
//! - Any disconnect / idle gap > 30 minutes (1800s) resets the baseline cleanly so a mouse
//!   recharged on an external wall adapter isn't trapped on a stale cached percentage.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::registry::{
    Brand, ConnectionMode, ProtocolKind, VID_ASUS_ROG, VID_ATK, VID_COMPX, VID_ENDGAME_GEAR,
    VID_FINALMOUSE, VID_LAMZU_37B0, VID_LAMZU_373E, VID_LOGITECH, VID_MCHOSE_41E4, VID_MCHOSE_3837,
    VID_MCHOSE_5253, VID_MCHOSE_A5, VID_NINJUTSO_093A, VID_NINJUTSO_1915, VID_PULSAR, VID_RAPOO,
    VID_RAZER, VID_SCYROX_V2, VID_VAXEE, VID_VGN_391D, VID_WLMOUSE, VID_ZOWIE,
    wlmouse_canonical_pid,
};

/// Disconnect / gap threshold after which cached baseline resets (30 minutes).
pub const RESET_GAP_SECS: u64 = 1800;
/// Minimum interval before applying gradual up/down steps (60 seconds).
pub const HOLD_WINDOW_SECS: u64 = 60;
/// Maximum upward display rate while charging (+0.028 %/s = +1.68 %/min, matches Bibimbap `R()`).
pub const CHARGE_RATE_PCT_PER_SEC: f64 = 0.028;
/// Maximum downward display rate while discharging (-0.014 %/s = -0.84 %/min, matches Bibimbap `R()`).
pub const DISCHARGE_RATE_PCT_PER_SEC: f64 = 0.014;

/// Cached per-mouse battery state persisted in plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedBattery {
    pub key: String,
    pub level: u8,
    pub level_ts: u64,
    pub seen_ts: u64,
    pub name: Option<String>,
    /// Whether the mouse was charging at the last persisted reading (prevents discharging dwell
    /// time or idle-skip gaps from being credited as charging ramp time upon cable plug-in).
    pub charging: bool,
}

/// Lightweight sibling descriptor used to unify wired & wireless cache keys of one physical mouse.
#[derive(Clone, Copy, Debug)]
pub struct SiblingEndpoint<'a> {
    pub key: &'a str,
    pub brand: Brand,
    pub protocol: ProtocolKind,
    pub connection: ConnectionMode,
    pub online: bool,
}

/// Builds a stable per-mouse cache key.
/// Prefers the 3-byte CompX RF address (`addr_xxxxxx`) so wired and 2.4G modes of the same mouse
/// share one cache entry; falls back to `vid_pid` (`3710_5504`).
pub fn make_device_key(addr: Option<[u8; 3]>, vid: u16, pid: u16) -> String {
    if let Some([a0, a1, a2]) = addr
        && (a0 != 0 || a1 != 0 || a2 != 0)
    {
        return format!("addr_{a0:02x}{a1:02x}{a2:02x}");
    }
    let canonical_pid = if vid == VID_WLMOUSE {
        wlmouse_canonical_pid(pid)
    } else {
        pid
    };
    format!("{vid:04x}_{canonical_pid:04x}")
}

fn cache_entry_matches_brand(entry: &CachedBattery, brand: Brand) -> bool {
    if let Some(name) = entry.name.as_deref() {
        let lower = name.to_ascii_lowercase();
        let hit = match brand {
            Brand::Pulsar => {
                lower.contains("pulsar")
                    || lower.contains("tenz")
                    || lower.contains("x2")
                    || lower.contains("xlite")
                    || lower.contains("feinmann")
                    || lower.contains("zywoo")
                    || lower.contains("susanto")
            }
            Brand::Scyrox => lower.contains("scyrox"),
            Brand::Atk => lower.contains("atk") || lower.contains("vxe") || lower.contains("vgn"),
            Brand::Wlmouse => {
                lower.contains("wlmouse")
                    || lower.contains("beast")
                    || lower.contains("huan")
                    || lower.contains("ying")
                    || lower.contains("sword")
                    || lower.contains("strider")
                    || lower.contains("miao")
            }
            Brand::Lamzu => {
                lower.contains("lamzu")
                    || lower.contains("maya")
                    || lower.contains("atlantis")
                    || lower.contains("thorn")
                    || lower.contains("inca")
                    || lower.contains("paro")
                    || lower.contains("tachi")
            }
            Brand::Zowie => lower.contains("zowie") || lower.contains("benq"),
            Brand::Mchose => lower.contains("mchose"),
            Brand::Razer => {
                lower.contains("razer")
                    || lower.contains("viper")
                    || lower.contains("deathadder")
                    || lower.contains("basilisk")
                    || lower.contains("cobra")
                    || lower.contains("naga")
                    || lower.contains("orochi")
            }
            Brand::Logitech => {
                lower.contains("logitech")
                    || lower.contains("superlight")
                    || lower.contains("lightspeed")
                    || lower.contains("mx master")
                    || lower.contains("g pro")
                    || lower.contains("g502")
            }
            Brand::Vgn => lower.contains("vgn") || lower.contains("vxe") || lower.contains("mad r"),
            Brand::Finalmouse => {
                lower.contains("finalmouse")
                    || lower.contains("ultralightx")
                    || lower.contains("starlight")
            }
            Brand::Rapoo => {
                lower.contains("rapoo") || lower.contains("vt9") || lower.contains("vt3")
            }
            Brand::AsusRog => {
                lower.contains("rog")
                    || lower.contains("asus")
                    || lower.contains("harpe")
                    || lower.contains("keris")
                    || lower.contains("gladius")
            }
            Brand::EndgameGear => {
                lower.contains("endgame") || lower.contains("op1") || lower.contains("xm2")
            }
            Brand::Vaxee => {
                lower.contains("vaxee")
                    || lower.contains("np-01")
                    || lower.contains("outset")
                    || lower.contains("xe v2")
            }
            Brand::Ninjutso => lower.contains("ninjutso") || lower.contains("sora"),
        };
        if hit {
            return true;
        }
    }
    let k = entry.key.to_ascii_lowercase();
    match brand {
        Brand::Pulsar => k.starts_with(&format!("{VID_PULSAR:04x}_")),
        Brand::Scyrox => {
            k.starts_with(&format!("{VID_SCYROX_V2:04x}_"))
                || k.starts_with(&format!("{VID_COMPX:04x}_"))
        }
        Brand::Atk => k.starts_with(&format!("{VID_ATK:04x}_")),
        Brand::Wlmouse => k.starts_with(&format!("{VID_WLMOUSE:04x}_")),
        Brand::Lamzu => {
            k.starts_with(&format!("{VID_LAMZU_373E:04x}_"))
                || k.starts_with(&format!("{VID_LAMZU_37B0:04x}_"))
                || k.starts_with(&format!("{VID_COMPX:04x}_"))
        }
        Brand::Zowie => k.starts_with(&format!("{VID_ZOWIE:04x}_")),
        Brand::Mchose => {
            k.starts_with(&format!("{VID_MCHOSE_A5:04x}_"))
                || k.starts_with(&format!("{VID_MCHOSE_3837:04x}_"))
                || k.starts_with(&format!("{VID_MCHOSE_5253:04x}_"))
                || k.starts_with(&format!("{VID_MCHOSE_41E4:04x}_"))
        }
        Brand::Razer => k.starts_with(&format!("{VID_RAZER:04x}_")),
        Brand::Logitech => k.starts_with("logi_") || k.starts_with(&format!("{VID_LOGITECH:04x}_")),
        Brand::Vgn => {
            k.starts_with(&format!("{VID_VGN_391D:04x}_"))
                || k.starts_with(&format!("{VID_COMPX:04x}_"))
                || k.starts_with(&format!("{VID_ATK:04x}_"))
        }
        Brand::Finalmouse => k.starts_with(&format!("{VID_FINALMOUSE:04x}_")),
        Brand::Rapoo => k.starts_with(&format!("{VID_RAPOO:04x}_")),
        Brand::AsusRog => k.starts_with(&format!("{VID_ASUS_ROG:04x}_")),
        Brand::EndgameGear => k.starts_with(&format!("{VID_ENDGAME_GEAR:04x}_")),
        Brand::Vaxee => k.starts_with(&format!("{VID_VAXEE:04x}_")),
        Brand::Ninjutso => {
            k.starts_with(&format!("{VID_NINJUTSO_1915:04x}_"))
                || k.starts_with(&format!("{VID_NINJUTSO_093A:04x}_"))
        }
    }
}

fn unique_key<'a>(iter: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for k in iter {
        match found {
            None => found = Some(k),
            Some(prev) if prev == k => {}
            Some(_) => return None,
        }
    }
    found
}

/// Resolves the canonical cache key for an endpoint so wired and wireless modes of the same
/// physical mouse share one smoothing baseline even when wired USB omits the 3-byte RF address
/// (or uses a distinct wired PID such as `3710:7602` / `395A:000F`).
#[allow(clippy::too_many_arguments)]
pub fn resolve_canonical_key(
    addr: Option<[u8; 3]>,
    vid: u16,
    pid: u16,
    brand: Brand,
    protocol: ProtocolKind,
    connection: ConnectionMode,
    remembered_key: Option<&str>,
    siblings: &[SiblingEndpoint<'_>],
    cache: &BatteryCache,
) -> String {
    if let Some([a0, a1, a2]) = addr
        && (a0 != 0 || a1 != 0 || a2 != 0)
    {
        return format!("addr_{a0:02x}{a1:02x}{a2:02x}");
    }

    if connection == ConnectionMode::Wired {
        // 1. Prefer the unique offline wireless sibling of the same (brand, protocol): when a
        //    mouse switches from its 2.4G dongle to USB cable, its dongle drops offline immediately.
        if let Some(k) = unique_key(
            siblings
                .iter()
                .filter(|s| {
                    s.brand == brand
                        && s.protocol == protocol
                        && s.connection == ConnectionMode::Wireless
                        && !s.online
                })
                .map(|s| s.key),
        ) {
            return k.to_string();
        }
        // 2. Fallback to the unique wireless sibling of the same (brand, protocol) even if the
        //    dongle has not yet reported RF-unlinked during the hot-plug transition window.
        if let Some(k) = unique_key(
            siblings
                .iter()
                .filter(|s| {
                    s.brand == brand
                        && s.protocol == protocol
                        && s.connection == ConnectionMode::Wireless
                })
                .map(|s| s.key),
        ) {
            return k.to_string();
        }
        // 3. Previously linked key for this (vid, pid) in the current session.
        if let Some(k) = remembered_key {
            return k.to_string();
        }
        // 4. Cold-start / dongle-unplugged fallback: match the unique persisted `addr_*` or
        //    same-brand entry in `battery_cache.txt`.
        if let Some(k) = unique_key(
            cache
                .entries
                .iter()
                .filter(|e| e.key.starts_with("addr_") && cache_entry_matches_brand(e, brand))
                .map(|e| e.key.as_str()),
        ) {
            return k.to_string();
        }
        if let Some(k) = unique_key(
            cache
                .entries
                .iter()
                .filter(|e| cache_entry_matches_brand(e, brand))
                .map(|e| e.key.as_str()),
        ) {
            return k.to_string();
        }
    } else if let Some(k) = remembered_key {
        return k.to_string();
    }

    make_device_key(None, vid, pid)
}

/// Piecewise linear interpolation of a monotonic-descending millivolt discharge curve
/// (`mv_table[0] >= mv_table[1] >= ...` -> `pct_table`), clamped to `0..=100`.
pub fn interpolate_voltage_percent(mv: u16, mv_table: &[u16], pct_table: &[u8]) -> u8 {
    let n = mv_table.len().min(pct_table.len());
    if n == 0 {
        return 0;
    }
    if mv >= mv_table[0] {
        return pct_table[0].min(100);
    }
    if mv <= mv_table[n - 1] {
        return pct_table[n - 1].min(100);
    }
    for i in 0..(n - 1) {
        let hi_mv = mv_table[i];
        let lo_mv = mv_table[i + 1];
        if mv <= hi_mv && mv >= lo_mv {
            let span = u32::from(hi_mv.saturating_sub(lo_mv));
            if span == 0 {
                return pct_table[i].min(100);
            }
            let hi_pct = u32::from(pct_table[i]);
            let lo_pct = u32::from(pct_table[i + 1]);
            let num = u32::from(mv.saturating_sub(lo_mv)) * hi_pct.saturating_sub(lo_pct);
            return (lo_pct + (num + span / 2) / span).min(100) as u8;
        }
    }
    pct_table[n - 1].min(100)
}

/// Resolves the raw unsmoothed target percentage from protocol outputs.
/// CompX 17B prefers Bibimbap's voltage curve (`voltage_percent`) with firmware `0%`/`100%` edges;
/// ZOWIE & Logitech use voltage-curve fallback when direct firmware percentage isn't provided.
pub fn resolve_target_percent(
    protocol: ProtocolKind,
    raw_percent: Option<u8>,
    voltage_percent: Option<u8>,
    charging: bool,
) -> Option<u8> {
    match protocol {
        ProtocolKind::Compx17 => {
            if !charging && raw_percent == Some(0) {
                return Some(0);
            }
            if charging && raw_percent == Some(100) {
                return Some(100);
            }
            voltage_percent.or(raw_percent)
        }
        ProtocolKind::Zowie | ProtocolKind::Logitech | ProtocolKind::Finalmouse => {
            raw_percent.or(voltage_percent)
        }
        ProtocolKind::Scyrox64
        | ProtocolKind::Nordic54
        | ProtocolKind::Wlmouse
        | ProtocolKind::Wlmouse4k
        | ProtocolKind::Lamzu
        | ProtocolKind::Mchose
        | ProtocolKind::Razer
        | ProtocolKind::Rapoo
        | ProtocolKind::AsusRog
        | ProtocolKind::EndgameGear
        | ProtocolKind::Vaxee
        | ProtocolKind::Ninjutso => raw_percent,
    }
}

/// Computes `(display_level, new_level_ts)` from previous cached entry and new reading.
pub fn smooth_battery_level(
    prev: Option<&CachedBattery>,
    target: u8,
    raw_percent: Option<u8>,
    charging: bool,
    now_ts: u64,
) -> (u8, u64) {
    let target = target.min(100);
    let Some(prev) = prev else {
        return (target, now_ts);
    };

    // Clock rollback -> reset baseline cleanly.
    if now_ts < prev.seen_ts {
        return (target, now_ts);
    }

    // Genuine critical 0% on battery passes through immediately.
    if !charging && raw_percent == Some(0) {
        return (0, now_ts);
    }

    if charging {
        // Transition `not charging -> charging` (cable just plugged in):
        // NEVER apply the 30-min reset (idle-skip must not cause an instant jump to 99% spiked
        // charging terminal voltage) and NEVER credit prior discharging dwell time
        // (`now_ts - prev.level_ts`) as charging gain. Anchor the charging ramp clock to `now_ts`.
        if !prev.charging {
            return (prev.level, now_ts);
        }

        // Continuing charge session: never drop, and rate-limit strictly by elapsed charging time.
        if target <= prev.level {
            return (prev.level, prev.level_ts);
        }
        let elapsed_charge = now_ts.saturating_sub(prev.level_ts);
        if elapsed_charge < HOLD_WINDOW_SECS {
            return (prev.level, prev.level_ts);
        }
        let max_cap = if raw_percent == Some(100) { 100 } else { 99 };
        let allowed_gain = (CHARGE_RATE_PCT_PER_SEC * (elapsed_charge as f64))
            .round()
            .min(100.0) as u8;
        let max_up = prev.level.saturating_add(allowed_gain).min(max_cap);
        let next = target.min(max_up);
        if next != prev.level {
            (next, now_ts)
        } else {
            (prev.level, prev.level_ts)
        }
    } else {
        // On battery after a genuine disconnect / external wall-charger gap > 30 minutes:
        // open-circuit resting voltage is trustworthy, so reset the baseline cleanly.
        if now_ts.saturating_sub(prev.seen_ts) > RESET_GAP_SECS {
            return (target, now_ts);
        }

        // Just unplugged (`charging -> not charging`): never rise on post-charge float voltage
        // ("只跌不涨"), and anchor the discharge clock to `now_ts`.
        if prev.charging {
            return (prev.level, now_ts);
        }

        // Continuing on battery: never rise ("只跌不涨"), rate-limit sudden voltage dips.
        if target >= prev.level {
            return (prev.level, prev.level_ts);
        }
        let elapsed_level = now_ts.saturating_sub(prev.level_ts);
        if elapsed_level < HOLD_WINDOW_SECS {
            return (prev.level, prev.level_ts);
        }
        let allowed_drop = (DISCHARGE_RATE_PCT_PER_SEC * (elapsed_level as f64))
            .round()
            .min(100.0) as u8;
        let min_down = prev.level.saturating_sub(allowed_drop);
        let next = target.max(min_down);
        if next != prev.level {
            (next, now_ts)
        } else {
            (prev.level, prev.level_ts)
        }
    }
}

/// Plain-text battery cache (`battery_cache.txt`). Zero serde/JSON.
#[derive(Clone, Debug, Default)]
pub struct BatteryCache {
    pub entries: Vec<CachedBattery>,
}

fn sanitize_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ',' | '\r' | '\n' => ' ',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

impl BatteryCache {
    pub fn parse_str(content: &str) -> Self {
        let mut entries = Vec::new();
        let cleaned = content.strip_prefix('\u{FEFF}').unwrap_or(content);
        for raw_line in cleaned.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let parts: Vec<&str> = line.splitn(6, ',').map(str::trim).collect();
            if parts.len() < 3 {
                continue;
            }
            let key = parts[0];
            if key.is_empty() {
                continue;
            }
            let Ok(level) = parts[1].parse::<u8>() else {
                continue;
            };
            if level > 100 {
                continue;
            }
            let Ok(level_ts) = parts[2].parse::<u64>() else {
                continue;
            };
            let seen_ts = if parts.len() >= 4 {
                match parts[3].parse::<u64>() {
                    Ok(ts) => ts,
                    Err(_) => continue,
                }
            } else {
                level_ts
            };
            let name = parts
                .get(4)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let charging = parts
                .get(5)
                .is_some_and(|s| *s == "1" || s.eq_ignore_ascii_case("true"));

            if let Some(existing) = entries
                .iter_mut()
                .find(|e: &&mut CachedBattery| e.key == key)
            {
                existing.level = level;
                existing.level_ts = level_ts;
                existing.seen_ts = seen_ts;
                existing.charging = charging;
                if name.is_some() {
                    existing.name = name;
                }
            } else {
                entries.push(CachedBattery {
                    key: key.to_string(),
                    level,
                    level_ts,
                    seen_ts,
                    name,
                    charging,
                });
            }
        }
        Self { entries }
    }

    pub fn serialize(&self) -> String {
        let mut out =
            String::from("# battery_hub cache: key,level,level_ts,seen_ts,name,charging\n");
        for e in &self.entries {
            let clean = e.name.as_deref().map(sanitize_field).unwrap_or_default();
            let chg = u8::from(e.charging);
            out.push_str(&format!(
                "{},{},{},{},{},{}\n",
                e.key, e.level, e.level_ts, e.seen_ts, clean, chg
            ));
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&CachedBattery> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn upsert(
        &mut self,
        key: &str,
        level: u8,
        level_ts: u64,
        seen_ts: u64,
        name: Option<&str>,
        charging: bool,
    ) {
        let clean_name = name.map(sanitize_field).filter(|s| !s.is_empty());
        if let Some(existing) = self.entries.iter_mut().find(|e| e.key == key) {
            existing.level = level.min(100);
            existing.level_ts = level_ts;
            existing.seen_ts = seen_ts;
            existing.charging = charging;
            if clean_name.is_some() {
                existing.name = clean_name;
            }
        } else {
            self.entries.push(CachedBattery {
                key: key.to_string(),
                level: level.min(100),
                level_ts,
                seen_ts,
                name: clean_name,
                charging,
            });
        }
    }

    pub fn load_file(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse_str(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save_file(&self, path: &Path) -> bool {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(path, self.serialize()).is_ok() {
            return true;
        }
        // Fallback to %LOCALAPPDATA%\battery_hub\battery_cache.txt if exe dir is read-only.
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let fb = PathBuf::from(local)
                .join("battery_hub")
                .join("battery_cache.txt");
            if fb != path {
                if let Some(parent) = fb.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                return fs::write(fb, self.serialize()).is_ok();
            }
        }
        false
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Resolves default path for `battery_cache.txt` next to the executable (with %LOCALAPPDATA% fallback on load).
pub fn default_cache_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("battery_cache.txt");
        if candidate.exists() {
            return candidate;
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let fb = PathBuf::from(local)
                .join("battery_hub")
                .join("battery_cache.txt");
            if fb.exists() {
                return fb;
            }
        }
        return candidate;
    }
    PathBuf::from("battery_cache.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_key_prefers_nonzero_rf_addr_else_vid_pid() {
        assert_eq!(
            make_device_key(Some([0x2D, 0x7C, 0xA5]), 0x3710, 0x5504),
            "addr_2d7ca5"
        );
        assert_eq!(
            make_device_key(Some([0x00, 0x00, 0x00]), 0x3710, 0x7602),
            "3710_7602"
        );
        assert_eq!(make_device_key(None, 0x395A, 0x000D), "395a_000d");
    }

    #[test]
    fn target_percent_prefers_bibimbap_curve_on_compx17() {
        // CompX prefers voltage curve
        assert_eq!(
            resolve_target_percent(ProtocolKind::Compx17, Some(95), Some(99), true),
            Some(99)
        );
        // Charger IC complete (raw 100 while charging) overrides 99% cap
        assert_eq!(
            resolve_target_percent(ProtocolKind::Compx17, Some(100), Some(99), true),
            Some(100)
        );
        // Genuine critical 0% while on battery
        assert_eq!(
            resolve_target_percent(ProtocolKind::Compx17, Some(0), Some(1), false),
            Some(0)
        );
        // Fallback to raw when voltage missing
        assert_eq!(
            resolve_target_percent(ProtocolKind::Compx17, Some(80), None, false),
            Some(80)
        );
        // Non-CompX uses firmware percent
        assert_eq!(
            resolve_target_percent(ProtocolKind::Scyrox64, Some(61), None, false),
            Some(61)
        );
    }

    #[test]
    fn smoother_suppresses_charging_spike_and_unplug_float_and_resets_after_30min() {
        // 1. Cold start -> uses fresh target directly
        let (lvl, lts) = smooth_battery_level(None, 99, Some(95), true, 1000);
        assert_eq!((lvl, lts), (99, 1000));

        // 2. Real TenZ 2.0 scenario: on battery at 71% for 25 minutes (level_ts=1000, seen_ts=2400),
        //    plugged into USB at t=2500 (4194 mV -> target 99%): MUST NOT credit prior discharging
        //    dwell time as charging gain, and anchors level_ts=2500!
        let prev_discharging = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 71,
            level_ts: 1000,
            seen_ts: 2400,
            name: Some("TenZ 2.0".into()),
            charging: false,
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev_discharging), 99, Some(95), true, 2500);
        assert_eq!((lvl, lts), (71, 2500));

        // 3. After 20s of charging: still within 60s hold window -> holds 71% anchored at 2500
        let prev_charging = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 71,
            level_ts: 2500,
            seen_ts: 2500,
            name: Some("TenZ 2.0".into()),
            charging: true,
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev_charging), 99, Some(95), true, 2520);
        assert_eq!((lvl, lts), (71, 2500));

        // 4. After 120s of actual charging: max rise = round(0.028 * 120) = 3% -> 74%
        let (lvl, lts) = smooth_battery_level(Some(&prev_charging), 99, Some(95), true, 2620);
        assert_eq!((lvl, lts), (74, 2620));

        // 5. Unplugged 30s later with 4122 mV float voltage (target 100%, charging=false):
        //    must NOT rise ("只跌不涨"), and anchors discharge clock to 2650!
        let prev_charged = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 74,
            level_ts: 2620,
            seen_ts: 2620,
            name: None,
            charging: true,
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 100, Some(100), false, 2650);
        assert_eq!((lvl, lts), (74, 2650));

        // On battery 10 minutes later, if voltage still reads higher (85%), must NOT rise
        let prev_on_bat = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 74,
            level_ts: 2650,
            seen_ts: 2650,
            name: None,
            charging: false,
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev_on_bat), 85, Some(85), false, 3250);
        assert_eq!((lvl, lts), (74, 2650));

        // 6. Normal discharge drop after 10 minutes (600s): max drop = round(0.014 * 600) = 8%
        let (lvl, lts) = smooth_battery_level(Some(&prev_on_bat), 70, Some(70), false, 3250);
        assert_eq!((lvl, lts), (70, 3250));

        // Sudden large voltage dip after only 60s -> clamped to -1%
        let (lvl, lts) = smooth_battery_level(Some(&prev_on_bat), 50, Some(50), false, 2710);
        assert_eq!((lvl, lts), (73, 2710));

        // 7. Wall charger reconnect on battery after > 30 minutes (seen_ts gap = 1801s) -> resets to 100%
        let (lvl, lts) =
            smooth_battery_level(Some(&prev_on_bat), 100, Some(100), false, 2650 + 1801);
        assert_eq!((lvl, lts), (100, 2650 + 1801));

        // 8. Critical 0% on battery passes through immediately
        let (lvl, lts) = smooth_battery_level(Some(&prev_on_bat), 0, Some(0), false, 2670);
        assert_eq!((lvl, lts), (0, 2670));
    }

    #[test]
    fn wireless_75_after_idle_gap_plugged_into_4194mv_charger_locks_at_75_and_ramps_smoothly() {
        // Mouse was last seen wirelessly at 75% (not charging), then PC sat idle for 45 minutes
        // (2700s > RESET_GAP_SECS) so background polling was skipped; user suddenly plugs in USB
        // cable and mouse reports charging=true, 4194 mV (target=99%, raw=95%).
        let prev = CachedBattery {
            key: "addr_4c7665".into(),
            level: 75,
            level_ts: 10_000,
            seen_ts: 10_000,
            name: Some("Pulsar TenZ 2.0 Mini Misty Blue".into()),
            charging: false,
        };
        let plug_ts = 10_000 + 2_700;
        let (lvl_plug, lts_plug) = smooth_battery_level(Some(&prev), 99, Some(95), true, plug_ts);
        assert!(
            (75..=76).contains(&lvl_plug),
            "expected locked 75~76% on plug-in, got {lvl_plug}%"
        );
        assert_eq!(lvl_plug, 75);
        assert_eq!(lts_plug, plug_ts);

        // 60 seconds into charging: climbs smoothly by +2% to 77% (never jumps to 99%)
        let charging_state = CachedBattery {
            level: lvl_plug,
            level_ts: lts_plug,
            seen_ts: plug_ts,
            charging: true,
            ..prev
        };
        let (lvl_60s, lts_60s) =
            smooth_battery_level(Some(&charging_state), 99, Some(95), true, plug_ts + 60);
        assert_eq!((lvl_60s, lts_60s), (77, plug_ts + 60));
    }

    #[test]
    fn wired_without_rf_addr_shares_canonical_key_with_wireless_sibling_and_cache() {
        let mut cache = BatteryCache::default();
        cache.upsert(
            "addr_4c7665",
            75,
            10_000,
            10_000,
            Some("Pulsar TenZ 2.0 Mini Misty Blue"),
            false,
        );

        // Case A: Offline 2.4G dongle sibling in current poll -> wired 3710:7602 inherits addr_4c7665
        let siblings = [SiblingEndpoint {
            key: "addr_4c7665",
            brand: Brand::Pulsar,
            protocol: ProtocolKind::Compx17,
            connection: ConnectionMode::Wireless,
            online: false,
        }];
        let key_with_sibling = resolve_canonical_key(
            None,
            VID_PULSAR,
            0x7602,
            Brand::Pulsar,
            ProtocolKind::Compx17,
            ConnectionMode::Wired,
            None,
            &siblings,
            &cache,
        );
        assert_eq!(key_with_sibling, "addr_4c7665");

        // Case B: All-zero RF address on wired USB with dongle unplugged -> falls back to unique Pulsar cache key
        let key_from_cache = resolve_canonical_key(
            Some([0, 0, 0]),
            VID_PULSAR,
            0x7602,
            Brand::Pulsar,
            ProtocolKind::Compx17,
            ConnectionMode::Wired,
            None,
            &[],
            &cache,
        );
        assert_eq!(key_from_cache, "addr_4c7665");
    }

    #[test]
    fn cache_plain_text_roundtrip_and_3col_compat() {
        let mut cache = BatteryCache::default();
        cache.upsert(
            "addr_2d7ca5",
            75,
            1700000100,
            1700000200,
            Some("TenZ 2.0 Mini"),
            true,
        );
        cache.upsert("395a_000d", 61, 1700000000, 1700000200, None, false);

        let text = cache.serialize();
        let parsed = BatteryCache::parse_str(&text);
        assert_eq!(parsed.entries.len(), 2);
        let e1 = parsed.get("addr_2d7ca5").unwrap();
        assert_eq!(e1.level, 75);
        assert_eq!(e1.level_ts, 1700000100);
        assert_eq!(e1.seen_ts, 1700000200);
        assert_eq!(e1.name.as_deref(), Some("TenZ 2.0 Mini"));
        assert!(e1.charging);

        let e_scyrox = parsed.get("395a_000d").unwrap();
        assert!(!e_scyrox.charging);

        // Also accepts minimal 3-column and legacy 5-column formats + comments/blank lines
        let legacy = "# comment\n\n3710_5504, 82, 1700000500\naddr_4c7665,75,1000,1200,Pulsar TenZ 2.0\nbad,line\n";
        let parsed2 = BatteryCache::parse_str(legacy);
        assert_eq!(parsed2.entries.len(), 2);
        let e2 = parsed2.get("3710_5504").unwrap();
        assert_eq!(
            (e2.level, e2.level_ts, e2.seen_ts, e2.charging),
            (82, 1700000500, 1700000500, false)
        );
        let e3 = parsed2.get("addr_4c7665").unwrap();
        assert_eq!(e3.name.as_deref(), Some("Pulsar TenZ 2.0"));
        assert!(!e3.charging);
    }
}
