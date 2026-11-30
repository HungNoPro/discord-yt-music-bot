use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use poise::serenity_prelude as serenity;
use tracing::{info, warn};

/// Cài đặt lưu bền vững cho từng server trong `settings.json`.
#[derive(Debug, Clone)]
pub struct GuildSettings {
    pub volume_percent: u32,
    pub crossfade_secs: u64,
    pub autoplay_enabled: bool,
    pub sponsorblock_enabled: bool,
    pub lyrics_enabled: bool,
}

impl Default for GuildSettings {
    fn default() -> Self {
        Self {
            volume_percent: 100,
            crossfade_secs: 5,
            autoplay_enabled: true,
            sponsorblock_enabled: true,
            lyrics_enabled: false,
        }
    }
}

#[derive(Clone)]
pub struct SettingsStore {
    path: Arc<PathBuf>,
    guilds: Arc<Mutex<HashMap<u64, GuildSettings>>>,
}

impl SettingsStore {
    /// Nạp `settings.json` nằm ngay cạnh file `.exe` (tự tạo mặc định khi có thay đổi).
    pub fn load_default() -> Self {
        let path = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join("settings.json")))
            .unwrap_or_else(|| PathBuf::from("settings.json"));

        let mut map = HashMap::new();

        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(content) => {
                    if let Ok(root) = serde_json::from_str::<serde_json::Value>(&content) {
                        if let Some(guilds_obj) = root.get("guilds").and_then(|v| v.as_object()) {
                            for (gid_str, val) in guilds_obj {
                                let Ok(gid) = gid_str.parse::<u64>() else {
                                    continue;
                                };
                                let def = GuildSettings::default();
                                let gs = GuildSettings {
                                    volume_percent: val
                                        .get("volume_percent")
                                        .and_then(|v| v.as_u64())
                                        .map(|v| (v as u32).min(200))
                                        .unwrap_or(def.volume_percent),
                                    crossfade_secs: val
                                        .get("crossfade_secs")
                                        .and_then(|v| v.as_u64())
                                        .map(|v| v.min(12))
                                        .unwrap_or(def.crossfade_secs),
                                    autoplay_enabled: val
                                        .get("autoplay_enabled")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(def.autoplay_enabled),
                                    sponsorblock_enabled: val
                                        .get("sponsorblock_enabled")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(def.sponsorblock_enabled),
                                    lyrics_enabled: val
                                        .get("lyrics_enabled")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(def.lyrics_enabled),
                                };
                                map.insert(gid, gs);
                            }
                        }
                        info!(
                            "⚙️ Đã nạp cài đặt cho {} máy chủ từ: {}",
                            map.len(),
                            path.display()
                        );
                    } else {
                        warn!(
                            "File {} không đúng định dạng JSON, sẽ dùng cài đặt mặc định.",
                            path.display()
                        );
                    }
                }
                Err(err) => {
                    warn!("Không thể đọc {}: {:?}", path.display(), err);
                }
            }
        } else {
            info!(
                "⚙️ Chưa có file cài đặt — sẽ tự tạo {} khi bạn thay đổi thiết lập.",
                path.display()
            );
        }

        Self {
            path: Arc::new(path),
            guilds: Arc::new(Mutex::new(map)),
        }
    }

    pub fn get(&self, guild_id: serenity::GuildId) -> GuildSettings {
        let Ok(map) = self.guilds.lock() else {
            return GuildSettings::default();
        };
        map.get(&guild_id.get()).cloned().unwrap_or_default()
    }

    pub fn update<F>(&self, guild_id: serenity::GuildId, f: F) -> GuildSettings
    where
        F: FnOnce(&mut GuildSettings),
    {
        let (updated, snapshot) = {
            let Ok(mut map) = self.guilds.lock() else {
                return GuildSettings::default();
            };
            let entry = map.entry(guild_id.get()).or_default();
            f(entry);
            let cloned = entry.clone();
            (cloned, map.clone())
        };

        self.save_snapshot(&snapshot);
        updated
    }

    fn save_snapshot(&self, snapshot: &HashMap<u64, GuildSettings>) {
        let mut guilds_map = serde_json::Map::new();
        for (gid, gs) in snapshot {
            guilds_map.insert(
                gid.to_string(),
                serde_json::json!({
                    "volume_percent": gs.volume_percent,
                    "crossfade_secs": gs.crossfade_secs,
                    "autoplay_enabled": gs.autoplay_enabled,
                    "sponsorblock_enabled": gs.sponsorblock_enabled,
                    "lyrics_enabled": gs.lyrics_enabled
                }),
            );
        }
        let root = serde_json::json!({ "guilds": guilds_map });
        let Ok(pretty) = serde_json::to_string_pretty(&root) else {
            return;
        };

        let tmp_path = self.path.with_extension("json.tmp");
        if fs::write(&tmp_path, &pretty).is_ok() && fs::rename(&tmp_path, self.path.as_ref()).is_ok()
        {
            return;
        }
        if let Err(err) = fs::write(self.path.as_ref(), &pretty) {
            warn!("Không thể lưu {}: {:?}", self.path.display(), err);
        }
    }
}
