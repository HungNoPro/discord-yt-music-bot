use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::input::Input;
use songbird::tracks::Track;
use songbird::{Event, EventContext, EventHandler as VoiceEventHandler, Songbird};
use tracing::{info, warn};

use crate::autoplay;
use crate::crossfade;
use crate::ffmpeg_source::FfmpegYtdlSource;
use crate::panel;
use crate::sponsorblock;
use crate::state::{
    GuildSessionRegistry, GuildVolumeRegistry, IdleTimerRegistry, RecentTrack, TrackMeta,
};

/// Bắt sự kiện TrackEvent::End để tự động gợi ý bài liên quan (Autoplay) hoặc đếm ngược rời kênh khi hết hàng đợi.
pub struct TrackEndNotifier {
    pub guild_id: serenity::GuildId,
    pub http: Arc<serenity::Http>,
    pub http_client: reqwest::Client,
    pub manager: Arc<Songbird>,
    pub idle_timers: IdleTimerRegistry,
    pub guild_volumes: GuildVolumeRegistry,
    pub sessions: GuildSessionRegistry,
    pub idle_timeout: Duration,
}

#[serenity::async_trait]
impl VoiceEventHandler for TrackEndNotifier {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        let Some(call_lock) = self.manager.get(self.guild_id) else {
            return None;
        };

        let is_queue_empty = {
            let call = call_lock.lock().await;
            call.queue().is_empty()
        };

        if !is_queue_empty {
            return None;
        }

        // Nếu bài vừa kết thúc bị lỗi phát -> tuyệt đối KHÔNG gọi Autoplay (tránh vòng lặp lỗi vô tận ăn full CPU!)
        let last_errored = self.sessions.was_last_track_errored(self.guild_id).await;
        if !last_errored
            && autoplay::enqueue_next_autoplay_track(
                &self.http_client,
                self.guild_id,
                &self.manager,
                &self.sessions,
                &self.guild_volumes,
            )
            .await
        {
            self.idle_timers.cancel(self.guild_id).await;
            return None;
        }

        panel::mark_queue_idle(&self.http, self.guild_id, &self.sessions).await;

        let guild_id = self.guild_id;
        let http = Arc::clone(&self.http);
        let manager = Arc::clone(&self.manager);
        let timeout = self.idle_timeout;
        let timers = self.idle_timers.clone();
        let sessions = self.sessions.clone();

        info!(
            "Hàng đợi trống tại guild {}. Bắt đầu đếm ngược {}s để tự động rời kênh.",
            guild_id,
            timeout.as_secs()
        );

        let task = tokio::spawn(async move {
            tokio::time::sleep(timeout).await;

            if let Some(call_lock) = manager.get(guild_id) {
                let still_empty = {
                    let call = call_lock.lock().await;
                    call.queue().is_empty()
                };
                if still_empty {
                    panel::close_session_panel(
                        &http,
                        guild_id,
                        &sessions,
                        "Hết nhạc lâu quá không thấy anh gọi thêm bài, em xin phép rời kênh trước nha. Lúc nào muốn nghe lại cứ gọi em!",
                    )
                    .await;
                    if let Err(err) = manager.leave(guild_id).await {
                        warn!("Không thể tự động rời kênh tại guild {}: {:?}", guild_id, err);
                    } else {
                        info!("Đã tự động rời kênh voice tại guild {} do không có nhạc.", guild_id);
                    }
                }
            }
            timers.cancel(guild_id).await;
        });

        self.idle_timers.set(guild_id, task.abort_handle()).await;
        None
    }
}

/// Khi bài hát mới bắt đầu phát (hoặc được tiếp tục):
/// - Hủy timer rời kênh & áp dụng âm lượng đã lưu
/// - Cập nhật trạng thái kênh voice + Edit Panel duy nhất thông báo bài đang phát
/// - Khởi chạy đồng bộ Lyric thời gian thực nếu người dùng đang bật Lyrics!
pub struct TrackPlayNotifier {
    pub guild_id: serenity::GuildId,
    pub http: Arc<serenity::Http>,
    pub http_client: reqwest::Client,
    pub manager: Arc<Songbird>,
    pub idle_timers: IdleTimerRegistry,
    pub guild_volumes: GuildVolumeRegistry,
    pub sessions: GuildSessionRegistry,
}

#[serenity::async_trait]
impl VoiceEventHandler for TrackPlayNotifier {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        self.idle_timers.cancel(self.guild_id).await;
        self.sessions.reset_cookie_errors(self.guild_id).await;
        let vol = self.guild_volumes.get(self.guild_id).await;
        let mut is_crossfade_incoming = false;

        if let EventContext::Track(track_list) = ctx {
            for (_state, handle) in *track_list {
                let uuid_str = handle.uuid().to_string();
                let meta = handle.data::<TrackMeta>();
                self.sessions
                    .record_history(
                        self.guild_id,
                        RecentTrack {
                            video_id: sponsorblock::extract_youtube_video_id(&meta.source_url),
                            title: meta.title.clone(),
                            artist: meta.artist.clone(),
                            meta: (*meta).clone(),
                        },
                    )
                    .await;

                if self.sessions.is_fading_track(self.guild_id, &uuid_str).await {
                    is_crossfade_incoming = true;
                } else {
                    let _ = handle.set_volume(vol);
                }
            }
        }

        // Nếu bài mới vừa được Crossfade kích hoạt ở mức âm lượng 0.0 -> để Crossfade hoàn tất fade rồi cập nhật Panel mượt mà!
        if is_crossfade_incoming {
            return None;
        }

        self.sessions.set_lyric_state(self.guild_id, None, None).await;

        panel::sync_panel_and_status(
            &self.http,
            self.guild_id,
            &self.manager,
            &self.sessions,
            &self.guild_volumes,
            true,
        )
        .await;

        panel::spawn_lyric_sync_if_enabled(
            Arc::clone(&self.http),
            self.http_client.clone(),
            self.guild_id,
            Arc::clone(&self.manager),
            self.sessions.clone(),
            self.guild_volumes.clone(),
        )
        .await;

        sponsorblock::spawn_watcher_if_enabled(
            self.http_client.clone(),
            self.guild_id,
            Arc::clone(&self.manager),
            self.sessions.clone(),
        )
        .await;

        crossfade::spawn_watcher_if_enabled(
            Arc::clone(&self.http),
            self.http_client.clone(),
            self.guild_id,
            Arc::clone(&self.manager),
            self.sessions.clone(),
            self.guild_volumes.clone(),
        )
        .await;

        None
    }
}

/// Khi bài hát bị tạm dừng: cập nhật trạng thái kênh voice & Edit Panel sang trạng thái tạm dừng.
pub struct TrackPauseNotifier {
    pub guild_id: serenity::GuildId,
    pub http: Arc<serenity::Http>,
    pub manager: Arc<Songbird>,
    pub guild_volumes: GuildVolumeRegistry,
    pub sessions: GuildSessionRegistry,
}

#[serenity::async_trait]
impl VoiceEventHandler for TrackPauseNotifier {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        panel::sync_panel_and_status(
            &self.http,
            self.guild_id,
            &self.manager,
            &self.sessions,
            &self.guild_volumes,
            true,
        )
        .await;
        None
    }
}

/// Ghi log nếu gặp lỗi giải mã hoặc stream âm thanh.
/// Nếu phát hiện lỗi cookie YouTube 2 lần liên tiếp -> tự dừng nhạc, rời kênh và gọi chủ bot cứu!
pub struct TrackErrorNotifier {
    pub guild_id: serenity::GuildId,
    pub http: Arc<serenity::Http>,
    pub manager: Arc<Songbird>,
    pub idle_timers: IdleTimerRegistry,
    pub sessions: GuildSessionRegistry,
    pub owner_id: Option<serenity::UserId>,
}

fn is_cookie_error(err_debug: &str) -> bool {
    let lower = err_debug.to_lowercase();
    lower.contains("cookies are no longer valid")
        || lower.contains("sign in to confirm")
        || lower.contains("confirm you're not a bot")
        || lower.contains("confirm you’re not a bot")
        || lower.contains("cookies file must be")
        || lower.contains("--cookies")
}

fn is_format_probe_error(err_debug: &str) -> bool {
    let lower = err_debug.to_lowercase();
    lower.contains("no suitable format reader found") || lower.contains("parse(unsupported")
}

fn is_node_oom_error(err_debug: &str) -> bool {
    let lower = err_debug.to_lowercase();
    lower.contains("returncode: -9") || lower.contains("error running node process")
}

#[serenity::async_trait]
impl VoiceEventHandler for TrackErrorNotifier {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(track_list) = ctx {
            let mut saw_cookie_err = false;
            let mut retry_candidate: Option<(TrackMeta, f32, bool)> = None;

            for (state, handle) in *track_list {
                let err_str = format!("{:?}", state.playing);
                warn!(
                    "Lỗi phát track {:?} tại guild {}: {}",
                    handle.uuid(),
                    self.guild_id,
                    err_str
                );
                if is_cookie_error(&err_str) {
                    saw_cookie_err = true;
                } else if (is_format_probe_error(&err_str) || is_node_oom_error(&err_str))
                    && retry_candidate.is_none()
                {
                    let meta = handle.data::<TrackMeta>();
                    if !meta.retried_with_ffmpeg {
                        let oom_retry = is_node_oom_error(&err_str);
                        retry_candidate = Some(((*meta).clone(), state.volume, oom_retry));
                    }
                }
            }

            // Tự động phục hồi 1 lần qua ống `yt-dlp | ffmpeg` nếu luồng HTTP gốc không giải mã được hoặc node bị OOM (-9)
            // Đánh dấu last_track_errored ngay trước khi retry để Autoplay không chèn thêm bài mới chồng lên lúc đang thử lại (tránh OOM dây chuyền).
            // Khi bài retry phát thành công, TrackPlayNotifier sẽ tự động xóa cờ này!
            if let Some((mut retry_meta, vol, oom_retry)) = retry_candidate {
                self.sessions.mark_track_errored(self.guild_id).await;
                retry_meta.retried_with_ffmpeg = true;
                if oom_retry {
                    info!(
                        "Bài '{}' bị OOM khi chạy node (-9) -> đợi 1.5s cho RAM hạ rồi thử phát lại 1 lần!",
                        retry_meta.title
                    );
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                } else {
                    info!(
                        "Bài '{}' lỗi nhận diện định dạng gốc -> tự động phát lại qua ống yt-dlp | ffmpeg!",
                        retry_meta.title
                    );
                }
                if let Some(call_lock) = self.manager.get(self.guild_id) {
                    let input: Input = if retry_meta.start_offset.is_zero() {
                        FfmpegYtdlSource::new(retry_meta.source_url.clone()).into()
                    } else {
                        FfmpegYtdlSource::new_at(
                            retry_meta.source_url.clone(),
                            retry_meta.start_offset,
                        )
                        .into()
                    };
                    let preload = retry_meta
                        .duration
                        .map(|d| d.saturating_sub(Duration::from_secs(10)));
                    let track = Track::new_with_data(input, Arc::new(retry_meta)).volume(vol);
                    let mut call = call_lock.lock().await;
                    call.enqueue_with_preload(track, preload);
                    call.queue().modify_queue(|q| {
                        if q.len() >= 2 {
                            if let Some(last) = q.pop_back() {
                                q.insert(1, last);
                            }
                        }
                    });
                }
                return None;
            }

            self.sessions.mark_track_errored(self.guild_id).await;

            if saw_cookie_err {
                let count = self.sessions.increment_cookie_errors(self.guild_id).await;
                if count >= 2 {
                    warn!(
                        "Lỗi cookie YouTube {} lần liên tiếp tại guild {} -> tự động dừng nhạc và gọi chủ bot!",
                        count, self.guild_id
                    );
                    self.idle_timers.cancel(self.guild_id).await;
                    let text_channel_id = self
                        .sessions
                        .get(self.guild_id)
                        .await
                        .map(|s| s.text_channel_id);

                    if let Some(call_lock) = self.manager.get(self.guild_id) {
                        let mut call = call_lock.lock().await;
                        call.queue().stop();
                        call.stop();
                    }

                    panel::close_session_panel(
                        &self.http,
                        self.guild_id,
                        &self.sessions,
                        "Em bị lỗi cookie YouTube 2 lần liên tiếp nên tạm dừng phát nhạc rồi ạ...",
                    )
                    .await;
                    let _ = self.manager.leave(self.guild_id).await;

                    if let Some(chan_id) = text_channel_id {
                        let owner_ping = match self.owner_id {
                            Some(oid) => format!("<@{}>", oid.get()),
                            None => "@chủbot".to_string(),
                        };
                        let msg = format!("em bị lỗi cookie rồi, {owner_ping} cíu emmm");
                        let _ = chan_id
                            .send_message(&self.http, serenity::CreateMessage::new().content(msg))
                            .await;
                    }
                }
            }
        }
        None
    }
}
