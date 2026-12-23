use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::input::cached::Compressed;
use songbird::input::AuxMetadata;
use tokio::sync::Mutex;
use tokio::task::AbortHandle;

use crate::settings::SettingsStore;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Context<'a> = poise::Context<'a, Data, Error>;

/// Bộ icon PNG sắc nét từ Icons8 Fluency (thay thế hoàn toàn emoji mặc định).
pub const ICON_AUDIO_WAVE: &str = "https://img.icons8.com/fluency/96/audio-wave.png";
pub const ICON_YT_MUSIC: &str = "https://img.icons8.com/fluency/96/youtube-music.png";
pub const ICON_YOUTUBE: &str = "https://img.icons8.com/fluency/96/youtube-play.png";
pub const ICON_SOUNDCLOUD: &str = "https://img.icons8.com/fluency/96/soundcloud.png";
pub const ICON_SPOTIFY: &str = "https://img.icons8.com/fluency/96/spotify.png";

/// Metadata gắn kèm vào từng Track của Songbird để hiển thị trong Panel và /queue.
#[derive(Debug, Clone)]
pub struct TrackMeta {
    pub title: String,
    pub artist: Option<String>,
    pub source_url: String,
    pub thumbnail: Option<String>,
    pub duration: Option<Duration>,
    pub start_offset: Duration,
    pub is_live: bool,
    pub retried_with_ffmpeg: bool,
    pub requester: String,
    pub source_label: Option<String>,
    pub source_icon: Option<String>,
    pub accent_color: u32,
}

impl TrackMeta {
    pub fn from_aux(
        aux: Option<AuxMetadata>,
        fallback_query: &str,
        requester: String,
        source_label: Option<String>,
        source_icon: Option<String>,
        accent_color: u32,
    ) -> Self {
        match aux {
            Some(meta) => Self {
                title: meta
                    .title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| fallback_query.to_string()),
                artist: meta.artist.or(meta.channel),
                source_url: meta
                    .source_url
                    .unwrap_or_else(|| fallback_query.to_string()),
                thumbnail: meta.thumbnail,
                duration: meta.duration,
                start_offset: Duration::ZERO,
                is_live: false,
                retried_with_ffmpeg: false,
                requester,
                source_label,
                source_icon,
                accent_color,
            },
            None => Self {
                title: fallback_query.to_string(),
                artist: None,
                source_url: fallback_query.to_string(),
                thumbnail: None,
                duration: None,
                start_offset: Duration::ZERO,
                is_live: false,
                retried_with_ffmpeg: false,
                requester,
                source_label,
                source_icon,
                accent_color,
            },
        }
    }

    pub fn formatted_duration(&self) -> String {
        format_duration_with_live(self.duration, self.is_live)
    }
}

/// Lưu thông tin bài hát vừa nghe để Autoplay gợi ý bài liên quan, chống lặp và hỗ trợ quay lại bài trước.
#[derive(Debug, Clone)]
pub struct RecentTrack {
    pub video_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub meta: TrackMeta,
}

/// Lưu phiên phát nhạc đang hoạt động của từng server (kênh text, kênh voice, Panel duy nhất, Lyric, SponsorBlock, Autoplay, Loop RAM Cache & Crossfade).
#[derive(Clone)]
pub struct GuildSession {
    pub text_channel_id: serenity::ChannelId,
    pub voice_channel_id: serenity::ChannelId,
    pub panel_message_id: Option<serenity::MessageId>,
    pub lyrics_enabled: bool,
    pub sponsorblock_enabled: bool,
    pub autoplay_enabled: bool,
    pub loop_enabled: bool,
    pub loop_cache: Option<(String, Compressed)>,
    pub loop_prefetching_url: Option<String>,
    pub crossfade_secs: u64,
    pub fading_track_uuid: Option<String>,
    pub consecutive_cookie_errors: u32,
    pub last_track_errored: bool,
    pub recent_history: VecDeque<RecentTrack>,
    pub current_lyric_block: Option<String>,
    pub current_position: Option<Duration>,
}

#[derive(Clone)]
pub struct GuildSessionRegistry {
    sessions: Arc<Mutex<HashMap<serenity::GuildId, GuildSession>>>,
    lyric_tasks: Arc<Mutex<HashMap<serenity::GuildId, AbortHandle>>>,
    sb_tasks: Arc<Mutex<HashMap<serenity::GuildId, AbortHandle>>>,
    crossfade_tasks: Arc<Mutex<HashMap<serenity::GuildId, AbortHandle>>>,
    panel_op_lock: Arc<Mutex<()>>,
    heavy_task_lock: Arc<Mutex<()>>,
    settings: SettingsStore,
}

impl GuildSessionRegistry {
    pub fn new(settings: SettingsStore) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            lyric_tasks: Arc::new(Mutex::new(HashMap::new())),
            sb_tasks: Arc::new(Mutex::new(HashMap::new())),
            crossfade_tasks: Arc::new(Mutex::new(HashMap::new())),
            panel_op_lock: Arc::new(Mutex::new(())),
            heavy_task_lock: Arc::new(Mutex::new(())),
            settings,
        }
    }

    /// Khóa tuần tự các tác vụ nền nặng (`yt-dlp` + `node` + Opus cache / pre-warm)
    /// để không chạy chồng nhiều tiến trình gây tràn RAM (`returncode: -9`) trên hosting nhỏ.
    /// Các tác vụ nhẹ (phản hồi lệnh, cập nhật Panel, Lyrics, Queue) không dùng khóa này nên vẫn chạy song song siêu nhanh!
    pub async fn lock_heavy_task(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.heavy_task_lock.lock().await
    }

    /// Khóa tuần tự các thao tác gửi/edit/đóng Panel để tuyệt đối không gửi trùng 2 Panel cùng lúc.
    pub async fn lock_panel(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.panel_op_lock.lock().await
    }

    pub async fn get(&self, guild_id: serenity::GuildId) -> Option<GuildSession> {
        let map = self.sessions.lock().await;
        map.get(&guild_id).cloned()
    }

    /// Cập nhật kênh voice & text hiện tại (giữ nguyên panel_message_id và toàn bộ cài đặt phiên).
    pub async fn upsert(
        &self,
        guild_id: serenity::GuildId,
        text_channel_id: serenity::ChannelId,
        voice_channel_id: serenity::ChannelId,
    ) {
        let mut map = self.sessions.lock().await;
        let (
            existing_panel,
            lyrics_enabled,
            sponsorblock_enabled,
            autoplay_enabled,
            loop_enabled,
            loop_cache,
            loop_prefetching_url,
            crossfade_secs,
            fading_track_uuid,
            recent_history,
            lyric_block,
            pos,
        ) = match map.get(&guild_id) {
            Some(s) if s.text_channel_id == text_channel_id => (
                s.panel_message_id,
                s.lyrics_enabled,
                s.sponsorblock_enabled,
                s.autoplay_enabled,
                s.loop_enabled,
                s.loop_cache.clone(),
                s.loop_prefetching_url.clone(),
                s.crossfade_secs,
                s.fading_track_uuid.clone(),
                s.recent_history.clone(),
                s.current_lyric_block.clone(),
                s.current_position,
            ),
            Some(s) => (
                None,
                s.lyrics_enabled,
                s.sponsorblock_enabled,
                s.autoplay_enabled,
                s.loop_enabled,
                s.loop_cache.clone(),
                s.loop_prefetching_url.clone(),
                s.crossfade_secs,
                s.fading_track_uuid.clone(),
                s.recent_history.clone(),
                None,
                None,
            ),
            None => {
                let saved = self.settings.get(guild_id);
                (
                    None,
                    saved.lyrics_enabled,
                    saved.sponsorblock_enabled,
                    saved.autoplay_enabled,
                    false,
                    None,
                    None,
                    saved.crossfade_secs,
                    None,
                    VecDeque::new(),
                    None,
                    None,
                )
            }
        };

        map.insert(
            guild_id,
            GuildSession {
                text_channel_id,
                voice_channel_id,
                panel_message_id: existing_panel,
                lyrics_enabled,
                sponsorblock_enabled,
                autoplay_enabled,
                loop_enabled,
                loop_cache,
                loop_prefetching_url,
                crossfade_secs,
                fading_track_uuid,
                consecutive_cookie_errors: 0,
                last_track_errored: false,
                recent_history,
                current_lyric_block: lyric_block,
                current_position: pos,
            },
        );
    }

    pub async fn set_panel_message(
        &self,
        guild_id: serenity::GuildId,
        message_id: serenity::MessageId,
    ) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.panel_message_id = Some(message_id);
        }
    }

    pub async fn toggle_lyrics(&self, guild_id: serenity::GuildId) -> bool {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.lyrics_enabled = !session.lyrics_enabled;
            if !session.lyrics_enabled {
                session.current_lyric_block = None;
            }
            let val = session.lyrics_enabled;
            self.settings.update(guild_id, |s| s.lyrics_enabled = val);
            val
        } else {
            let updated = self
                .settings
                .update(guild_id, |s| s.lyrics_enabled = !s.lyrics_enabled);
            updated.lyrics_enabled
        }
    }

    pub async fn set_lyric_state(
        &self,
        guild_id: serenity::GuildId,
        lyric_block: Option<String>,
        position: Option<Duration>,
    ) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.current_lyric_block = lyric_block;
            session.current_position = position;
        }
    }

    pub async fn set_lyric_task(&self, guild_id: serenity::GuildId, handle: AbortHandle) {
        let mut map = self.lyric_tasks.lock().await;
        if let Some(old) = map.insert(guild_id, handle) {
            old.abort();
        }
    }

    pub async fn stop_lyric_task(&self, guild_id: serenity::GuildId) {
        let mut map = self.lyric_tasks.lock().await;
        if let Some(handle) = map.remove(&guild_id) {
            handle.abort();
        }
    }

    pub async fn toggle_sponsorblock(&self, guild_id: serenity::GuildId) -> bool {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.sponsorblock_enabled = !session.sponsorblock_enabled;
            let val = session.sponsorblock_enabled;
            self.settings
                .update(guild_id, |s| s.sponsorblock_enabled = val);
            val
        } else {
            let updated = self
                .settings
                .update(guild_id, |s| s.sponsorblock_enabled = !s.sponsorblock_enabled);
            updated.sponsorblock_enabled
        }
    }

    pub async fn set_sponsorblock_task(&self, guild_id: serenity::GuildId, handle: AbortHandle) {
        let mut map = self.sb_tasks.lock().await;
        if let Some(old) = map.insert(guild_id, handle) {
            old.abort();
        }
    }

    pub async fn stop_sponsorblock_task(&self, guild_id: serenity::GuildId) {
        let mut map = self.sb_tasks.lock().await;
        if let Some(handle) = map.remove(&guild_id) {
            handle.abort();
        }
    }

    pub async fn toggle_autoplay(&self, guild_id: serenity::GuildId) -> bool {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.autoplay_enabled = !session.autoplay_enabled;
            let val = session.autoplay_enabled;
            self.settings.update(guild_id, |s| s.autoplay_enabled = val);
            val
        } else {
            let updated = self
                .settings
                .update(guild_id, |s| s.autoplay_enabled = !s.autoplay_enabled);
            updated.autoplay_enabled
        }
    }

    pub async fn toggle_loop(&self, guild_id: serenity::GuildId) -> bool {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.loop_enabled = !session.loop_enabled;
            if !session.loop_enabled {
                session.loop_cache = None;
                session.loop_prefetching_url = None;
            }
            session.loop_enabled
        } else {
            false
        }
    }

    /// Đảm bảo tại mỗi thời điểm chỉ có duy nhất 1 tác vụ nạp RAM Cache cho cùng 1 URL (tránh chạy song song 2 yt-dlp + node gây OOM -9).
    pub async fn try_begin_loop_prefetch(
        &self,
        guild_id: serenity::GuildId,
        source_url: &str,
    ) -> bool {
        let mut map = self.sessions.lock().await;
        let Some(session) = map.get_mut(&guild_id) else {
            return false;
        };
        if !session.loop_enabled {
            return false;
        }
        if session
            .loop_cache
            .as_ref()
            .is_some_and(|(url, _)| url == source_url)
        {
            return false;
        }
        if session.loop_prefetching_url.as_deref() == Some(source_url) {
            return false;
        }
        session.loop_prefetching_url = Some(source_url.to_string());
        true
    }

    pub async fn finish_loop_prefetch(&self, guild_id: serenity::GuildId, source_url: &str) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            if session.loop_prefetching_url.as_deref() == Some(source_url) {
                session.loop_prefetching_url = None;
            }
        }
    }

    pub async fn set_loop_cache(
        &self,
        guild_id: serenity::GuildId,
        source_url: String,
        cached: Compressed,
    ) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            if session.loop_prefetching_url.as_deref() == Some(source_url.as_str()) {
                session.loop_prefetching_url = None;
            }
            if session.loop_enabled {
                session.loop_cache = Some((source_url, cached));
            }
        }
    }

    pub async fn get_loop_cache(
        &self,
        guild_id: serenity::GuildId,
        source_url: &str,
    ) -> Option<Compressed> {
        let map = self.sessions.lock().await;
        map.get(&guild_id).and_then(|s| {
            s.loop_cache
                .as_ref()
                .filter(|(url, _)| url == source_url)
                .map(|(_, c)| c.new_handle())
        })
    }

    pub async fn clear_loop_cache(&self, guild_id: serenity::GuildId) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.loop_cache = None;
            session.loop_prefetching_url = None;
        }
    }

    pub async fn set_crossfade_secs(&self, guild_id: serenity::GuildId, secs: u64) -> u64 {
        let clamped = secs.min(12);
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.crossfade_secs = clamped;
        }
        self.settings
            .update(guild_id, |s| s.crossfade_secs = clamped);
        clamped
    }

    pub async fn set_fading_track(&self, guild_id: serenity::GuildId, uuid: Option<String>) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.fading_track_uuid = uuid;
        }
    }

    pub async fn is_fading_track(&self, guild_id: serenity::GuildId, uuid: &str) -> bool {
        let map = self.sessions.lock().await;
        map.get(&guild_id)
            .and_then(|s| s.fading_track_uuid.as_deref())
            .map(|id| id == uuid)
            .unwrap_or(false)
    }

    pub async fn set_crossfade_task(&self, guild_id: serenity::GuildId, handle: AbortHandle) {
        let mut map = self.crossfade_tasks.lock().await;
        if let Some(old) = map.insert(guild_id, handle) {
            old.abort();
        }
    }

    pub async fn stop_crossfade_task(&self, guild_id: serenity::GuildId) {
        let mut map = self.crossfade_tasks.lock().await;
        if let Some(handle) = map.remove(&guild_id) {
            handle.abort();
        }
    }

    /// Ghi nhận bài vừa phát vào lịch sử gần đây (tối đa 20 bài) phục vụ Autoplay & chống lặp.
    pub async fn record_history(&self, guild_id: serenity::GuildId, entry: RecentTrack) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            let duplicate_front = session.recent_history.front().map(|last| {
                (entry.video_id.is_some() && last.video_id == entry.video_id)
                    || last.title.eq_ignore_ascii_case(&entry.title)
            });
            if duplicate_front == Some(true) {
                return;
            }
            session.recent_history.push_front(entry);
            while session.recent_history.len() > 20 {
                session.recent_history.pop_back();
            }
        }
    }

    pub async fn increment_cookie_errors(&self, guild_id: serenity::GuildId) -> u32 {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.consecutive_cookie_errors = session.consecutive_cookie_errors.saturating_add(1);
            session.consecutive_cookie_errors
        } else {
            0
        }
    }

    pub async fn reset_cookie_errors(&self, guild_id: serenity::GuildId) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.consecutive_cookie_errors = 0;
            session.last_track_errored = false;
        }
    }

    pub async fn mark_track_errored(&self, guild_id: serenity::GuildId) {
        let mut map = self.sessions.lock().await;
        if let Some(session) = map.get_mut(&guild_id) {
            session.last_track_errored = true;
        }
    }

    pub async fn was_last_track_errored(&self, guild_id: serenity::GuildId) -> bool {
        let map = self.sessions.lock().await;
        map.get(&guild_id)
            .map(|s| s.last_track_errored)
            .unwrap_or(false)
    }

    /// Lấy bài hát ngay trước bài đang phát (và đẩy bài đang phát ra khỏi đầu lịch sử để bấm nhiều lần lùi sâu hơn).
    pub async fn pop_previous_track(&self, guild_id: serenity::GuildId) -> Option<TrackMeta> {
        let mut map = self.sessions.lock().await;
        let session = map.get_mut(&guild_id)?;
        if session.recent_history.len() < 2 {
            return None;
        }
        // Bỏ bài đang phát ở vị trí 0, trả về bài ngay trước đó (vị trí 1 mới trở thành vị trí 0)
        session.recent_history.pop_front();
        session.recent_history.front().map(|r| r.meta.clone())
    }

    pub async fn remove(&self, guild_id: serenity::GuildId) -> Option<GuildSession> {
        self.stop_lyric_task(guild_id).await;
        self.stop_sponsorblock_task(guild_id).await;
        self.stop_crossfade_task(guild_id).await;
        let mut map = self.sessions.lock().await;
        map.remove(&guild_id)
    }
}

/// Quản lý timer tự động rời kênh voice cho từng server (GuildId).
#[derive(Clone, Default)]
pub struct IdleTimerRegistry {
    timers: Arc<Mutex<HashMap<serenity::GuildId, AbortHandle>>>,
}

impl IdleTimerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn cancel(&self, guild_id: serenity::GuildId) {
        let mut map = self.timers.lock().await;
        if let Some(handle) = map.remove(&guild_id) {
            handle.abort();
        }
    }

    pub async fn set(&self, guild_id: serenity::GuildId, handle: AbortHandle) {
        let mut map = self.timers.lock().await;
        if let Some(old) = map.insert(guild_id, handle) {
            old.abort();
        }
    }
}

/// Lưu mức âm lượng (0.0..=2.0) theo từng server (đồng bộ bền vững vào `settings.json`).
#[derive(Clone)]
pub struct GuildVolumeRegistry {
    volumes: Arc<Mutex<HashMap<serenity::GuildId, f32>>>,
    settings: SettingsStore,
}

impl GuildVolumeRegistry {
    pub fn new(settings: SettingsStore) -> Self {
        Self {
            volumes: Arc::new(Mutex::new(HashMap::new())),
            settings,
        }
    }

    pub async fn get(&self, guild_id: serenity::GuildId) -> f32 {
        let map = self.volumes.lock().await;
        if let Some(&v) = map.get(&guild_id) {
            return v;
        }
        let saved = self.settings.get(guild_id);
        (saved.volume_percent as f32) / 100.0
    }

    pub async fn set(&self, guild_id: serenity::GuildId, vol: f32) {
        let clamped = vol.clamp(0.0, 2.0);
        {
            let mut map = self.volumes.lock().await;
            map.insert(guild_id, clamped);
        }
        let pct = (clamped * 100.0).round() as u32;
        self.settings.update(guild_id, |s| s.volume_percent = pct);
    }
}

/// Trạng thái dùng chung cho toàn bộ Poise framework.
pub struct Data {
    pub http_client: reqwest::Client,
    pub idle_timers: IdleTimerRegistry,
    pub guild_volumes: GuildVolumeRegistry,
    pub sessions: GuildSessionRegistry,
    pub idle_timeout: Duration,
    pub owner_id: Option<serenity::UserId>,
}

pub fn format_duration(duration: Option<Duration>) -> String {
    format_duration_with_live(duration, false)
}

pub fn format_duration_with_live(duration: Option<Duration>, is_live: bool) -> String {
    match duration {
        Some(d) => {
            let total_secs = d.as_secs();
            let hours = total_secs / 3600;
            let mins = (total_secs % 3600) / 60;
            let secs = total_secs % 60;
            if hours > 0 {
                format!("{hours}:{mins:02}:{secs:02}")
            } else {
                format!("{mins:02}:{secs:02}")
            }
        }
        None if is_live => "LIVE".to_string(),
        None => "--:--".to_string(),
    }
}
