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

use crate::registry::ProtocolKind;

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
    format!("{vid:04x}_{pid:04x}")
}

/// Resolves the raw unsmoothed target percentage from protocol outputs.
/// CompX 17B prefers Bibimbap's voltage curve (`voltage_percent`) with firmware `0%`/`100%` edges.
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
        ProtocolKind::Scyrox64 | ProtocolKind::Nordic54 => raw_percent,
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

    // Clock rollback or disconnect/idle gap > 30 minutes -> reset baseline cleanly.
    if now_ts < prev.seen_ts || now_ts.saturating_sub(prev.seen_ts) > RESET_GAP_SECS {
        return (target, now_ts);
    }

    // Genuine critical 0% on battery passes through immediately.
    if !charging && raw_percent == Some(0) {
        return (0, now_ts);
    }

    let elapsed_level = now_ts.saturating_sub(prev.level_ts);

    if charging {
        // Never drop while charging inside the 30-min window; cap upward jump rate.
        if target <= prev.level {
            return (prev.level, prev.level_ts);
        }
        if elapsed_level < HOLD_WINDOW_SECS {
            return (prev.level, prev.level_ts);
        }
        let max_cap = if raw_percent == Some(100) { 100 } else { 99 };
        let allowed_gain = (CHARGE_RATE_PCT_PER_SEC * (elapsed_level as f64)).round() as u8;
        let max_up = prev.level.saturating_add(allowed_gain).min(max_cap);
        let next = target.min(max_up);
        if next != prev.level {
            (next, now_ts)
        } else {
            (prev.level, prev.level_ts)
        }
    } else {
        // On battery (including right after unplugging): never rise ("只跌不涨").
        if target >= prev.level {
            return (prev.level, prev.level_ts);
        }
        if elapsed_level < HOLD_WINDOW_SECS {
            return (prev.level, prev.level_ts);
        }
        let allowed_drop = (DISCHARGE_RATE_PCT_PER_SEC * (elapsed_level as f64)).round() as u8;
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
            let parts: Vec<&str> = line.splitn(5, ',').map(str::trim).collect();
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

            if let Some(existing) = entries
                .iter_mut()
                .find(|e: &&mut CachedBattery| e.key == key)
            {
                existing.level = level;
                existing.level_ts = level_ts;
                existing.seen_ts = seen_ts;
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
                });
            }
        }
        Self { entries }
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from("# battery_hub cache: key,level,level_ts,seen_ts,name\n");
        for e in &self.entries {
            if let Some(name) = &e.name {
                let clean = sanitize_field(name);
                if !clean.is_empty() {
                    out.push_str(&format!(
                        "{},{},{},{},{}\n",
                        e.key, e.level, e.level_ts, e.seen_ts, clean
                    ));
                    continue;
                }
            }
            out.push_str(&format!(
                "{},{},{},{}\n",
                e.key, e.level, e.level_ts, e.seen_ts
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
    ) {
        let clean_name = name.map(sanitize_field).filter(|s| !s.is_empty());
        if let Some(existing) = self.entries.iter_mut().find(|e| e.key == key) {
            existing.level = level.min(100);
            existing.level_ts = level_ts;
            existing.seen_ts = seen_ts;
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

        // 2. Real TenZ 2.0 scenario: on battery at 71%, plugged into USB 20s later (4194 mV -> target 99%)
        let prev = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 71,
            level_ts: 1000,
            seen_ts: 1000,
            name: Some("TenZ 2.0".into()),
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev), 99, Some(95), true, 1020);
        assert_eq!(lvl, 71);
        assert_eq!(lts, 1000); // level_ts stays anchored so subsequent ticks accumulate elapsed time

        // 3. After 120s of charging: max rise = round(0.028 * 120) = 3% -> 74%
        let (lvl, lts) = smooth_battery_level(Some(&prev), 99, Some(95), true, 1120);
        assert_eq!(lvl, 74);
        assert_eq!(lts, 1120);

        // 4. Unplugged 30s later with 4122 mV float voltage (target 100%, charging=false):
        //    must NOT rise ("只跌不涨")!
        let prev_charged = CachedBattery {
            key: "addr_2d7ca5".into(),
            level: 74,
            level_ts: 1120,
            seen_ts: 1120,
            name: None,
        };
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 100, Some(100), false, 1150);
        assert_eq!(lvl, 74);
        assert_eq!(lts, 1120);

        // Even 10 minutes later on battery, if voltage still reads higher (85%), must NOT rise
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 85, Some(85), false, 1720);
        assert_eq!(lvl, 74);
        assert_eq!(lts, 1120);

        // 5. Normal discharge drop after 10 minutes (600s): max drop = round(0.014 * 600) = 8%
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 70, Some(70), false, 1720);
        assert_eq!(lvl, 70);
        assert_eq!(lts, 1720);

        // Sudden large voltage dip after only 60s -> clamped to -1%
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 50, Some(50), false, 1180);
        assert_eq!(lvl, 73);
        assert_eq!(lts, 1180);

        // 6. Wall charger reconnect after > 30 minutes (seen_ts gap = 1801s) -> resets baseline to 100%
        let (lvl, lts) =
            smooth_battery_level(Some(&prev_charged), 100, Some(100), false, 1120 + 1801);
        assert_eq!(lvl, 100);
        assert_eq!(lts, 1120 + 1801);

        // 7. Critical 0% on battery passes through immediately
        let (lvl, lts) = smooth_battery_level(Some(&prev_charged), 0, Some(0), false, 1140);
        assert_eq!(lvl, 0);
        assert_eq!(lts, 1140);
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
        );
        cache.upsert("395a_000d", 61, 1700000000, 1700000200, None);

        let text = cache.serialize();
        let parsed = BatteryCache::parse_str(&text);
        assert_eq!(parsed.entries.len(), 2);
        let e1 = parsed.get("addr_2d7ca5").unwrap();
        assert_eq!(e1.level, 75);
        assert_eq!(e1.level_ts, 1700000100);
        assert_eq!(e1.seen_ts, 1700000200);
        assert_eq!(e1.name.as_deref(), Some("TenZ 2.0 Mini"));

        // Also accepts minimal 3-column format (`key,level,timestamp`) + comments/blank lines
        let legacy = "# comment\n\n3710_5504, 82, 1700000500\nbad,line\n";
        let parsed2 = BatteryCache::parse_str(legacy);
        assert_eq!(parsed2.entries.len(), 1);
        let e2 = parsed2.get("3710_5504").unwrap();
        assert_eq!(
            (e2.level, e2.level_ts, e2.seen_ts),
            (82, 1700000500, 1700000500)
        );
    }
}
