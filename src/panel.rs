use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use songbird::tracks::{LoopState, PlayMode};
use songbird::Songbird;
use tracing::{debug, warn};

use crate::commands::music::control_buttons;
use crate::lyrics::{self, TrackLyrics};
use crate::state::{
    format_duration, GuildSessionRegistry, GuildVolumeRegistry, TrackMeta, ICON_AUDIO_WAVE,
};

/// Cắt chuỗi an toàn theo ký tự UTF-8 để không vượt giới hạn trạng thái kênh voice.
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Dòng khóa độ rộng tối đa (516px trên Discord Desktop) bằng ký tự Braille Blank vô hình,
/// vừa đủ rộng 1 dòng duy nhất để Panel không co giãn mà không tạo khoảng trống thừa.
const EMBED_WIDTH_LOCK: &str = "\u{200B}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{2800}\u{200B}";

/// Vẽ thanh tiến trình tối giản kiểu Apple Music (`━━━━━━━━●───────────────  01:12 / 03:21`).
fn render_progress_bar(
    position: Option<Duration>,
    duration: Option<Duration>,
    is_live: bool,
) -> String {
    const SEGMENTS: usize = 22;
    match (position, duration) {
        (Some(pos), Some(dur)) if dur.as_secs() > 0 => {
            let ratio = (pos.as_secs_f64() / dur.as_secs_f64()).clamp(0.0, 1.0);
            let filled = ((ratio * (SEGMENTS as f64)).round() as usize).min(SEGMENTS);
            let mut bar = String::with_capacity(SEGMENTS * 4);
            for i in 0..SEGMENTS {
                if i == filled {
                    bar.push('●');
                } else if i < filled {
                    bar.push('━');
                } else {
                    bar.push('─');
                }
            }
            if filled == SEGMENTS {
                bar.push('●');
            }
            format!(
                "`{}`  `{} / {}`",
                bar,
                format_duration(Some(pos)),
                format_duration(Some(dur))
            )
        }
        (_, Some(dur)) => format!(
            "`●──────────────────────`  `00:00 / {}`",
            format_duration(Some(dur))
        ),
        (_, None) if is_live => "`━━━━━━━━━━━━━━━━━━━━━━`  `LIVE`".to_string(),
        (Some(pos), None) => format!(
            "`━━━━━━━━━━━━━━━━━━━━━━`  `{} / --:--`",
            format_duration(Some(pos))
        ),
        (None, None) => "`●──────────────────────`  `00:00 / --:--`".to_string(),
    }
}

/// Đặt trạng thái (Voice Channel Status) cho kênh voice. Truyền `""` để xóa trạng thái.
pub async fn set_voice_status(
    http: &serenity::Http,
    voice_channel_id: serenity::ChannelId,
    status: &str,
) {
    let trimmed = truncate_chars(status, 120);
    let body = serde_json::json!({ "status": trimmed });
    if let Err(err) = http.edit_voice_status(voice_channel_id, &body, None).await {
        warn!(
            "Không thể cập nhật trạng thái kênh voice {} (cần quyền Set Voice Channel Status): {:?}",
            voice_channel_id, err
        );
    } else {
        debug!(
            "Đã cập nhật trạng thái kênh voice {} -> '{}'",
            voice_channel_id, trimmed
        );
    }
}

pub struct PanelBuildResult {
    pub embed: serenity::CreateEmbed,
    pub title: String,
    pub is_paused: bool,
    pub is_looping: bool,
    pub lyrics_enabled: bool,
    pub autoplay_enabled: bool,
}

/// Xây dựng Embed tối giản, hiện đại (dùng icon PNG Fluency + ký tự typographic đơn sắc, kèm Karaoke Lyric thời gian thực).
pub async fn build_live_panel_embed(
    guild_id: serenity::GuildId,
    manager: &Arc<Songbird>,
    sessions: &GuildSessionRegistry,
    guild_volumes: &GuildVolumeRegistry,
) -> Option<PanelBuildResult> {
    let call_lock = manager.get(guild_id)?;
    let tracks = {
        let call = call_lock.lock().await;
        call.queue().current_queue()
    };

    let current = tracks.first()?;
    let meta = current.data::<TrackMeta>();
    let info = current.get_info().await.ok();
    let is_paused = info
        .as_ref()
        .map(|i| i.playing == PlayMode::Pause)
        .unwrap_or(false);
    let live_position = info.as_ref().map(|i| meta.start_offset + i.position);
    let vol_percent = (guild_volumes.get(guild_id).await * 100.0).round() as u32;

    let session = sessions.get(guild_id).await;
    let is_looping = session.as_ref().map(|s| s.loop_enabled).unwrap_or(false)
        || info
            .as_ref()
            .map(|i| i.loops == LoopState::Infinite)
            .unwrap_or(false);
    let lyrics_enabled = session.as_ref().map(|s| s.lyrics_enabled).unwrap_or(false);
    let autoplay_enabled = session.as_ref().map(|s| s.autoplay_enabled).unwrap_or(true);
    let lyric_block = session.as_ref().and_then(|s| s.current_lyric_block.clone());
    let pos_to_show = live_position.or_else(|| session.and_then(|s| s.current_position));

    let author_label = if is_paused { "PAUSED" } else { "NOW PLAYING" };
    let author = serenity::CreateEmbedAuthor::new(author_label).icon_url(ICON_AUDIO_WAVE);

    let mut desc = String::new();
    if let Some(artist) = &meta.artist {
        desc.push_str(&format!("**{}**\n", artist));
    }
    desc.push_str(&render_progress_bar(pos_to_show, meta.duration, meta.is_live));

    if lyrics_enabled {
        desc.push_str("\n\n**LYRICS**\n");
        if let Some(block) = lyric_block {
            desc.push_str(&block);
        } else {
            desc.push_str(&lyrics::format_status_block(
                "··· Chờ em chút xíu, em đang lật tìm lời bài hát nè ···",
            ));
        }
    }

    // Khóa độ rộng Panel luôn đạt chuẩn rộng tối đa (tránh giãn/hẹp khi lời bài hát thay đổi)
    desc.push('\n');
    desc.push_str(EMBED_WIDTH_LOCK);

    let mut embed = serenity::CreateEmbed::new()
        .author(author)
        .title(&meta.title)
        .url(&meta.source_url)
        .description(desc)
        .field("◈ Âm lượng", format!("`{vol_percent}%`"), true)
        .field(
            "↻ Lặp bài",
            if is_looping { "`Bật`" } else { "`Tắt`" },
            true,
        )
        .field("✦ Yêu cầu bởi", format!("**{}**", meta.requester), true)
        .color(meta.accent_color);

    if let Some(thumb) = &meta.thumbnail {
        embed = embed.thumbnail(thumb.clone());
    }

    if tracks.len() > 1 {
        let mut upcoming = String::new();
        for (idx, handle) in tracks.iter().enumerate().skip(1).take(3) {
            let next_meta = handle.data::<TrackMeta>();
            upcoming.push_str(&format!(
                "`{idx:02}`  {}  •  `{}`\n",
                truncate_chars(&next_meta.title, 48),
                next_meta.formatted_duration()
            ));
        }
        if tracks.len() > 4 {
            upcoming.push_str(&format!("*+{} bài khác trong hàng đợi*", tracks.len() - 4));
        }
        embed = embed.field(
            format!("» Tiếp theo ({} bài)", tracks.len() - 1),
            upcoming,
            false,
        );
    }

    if let Some(label) = &meta.source_label {
        let mut footer = serenity::CreateEmbedFooter::new(label.clone());
        if let Some(icon) = &meta.source_icon {
            footer = footer.icon_url(icon.clone());
        }
        embed = embed.footer(footer);
    }

    Some(PanelBuildResult {
        embed,
        title: meta.title.clone(),
        is_paused,
        is_looping,
        lyrics_enabled,
        autoplay_enabled,
    })
}

/// Tạo mới hoặc **edit** lại đúng 1 tin nhắn Panel duy nhất + cập nhật Voice Channel Status.
pub async fn sync_panel_and_status(
    http: &Arc<serenity::Http>,
    guild_id: serenity::GuildId,
    manager: &Arc<Songbird>,
    sessions: &GuildSessionRegistry,
    guild_volumes: &GuildVolumeRegistry,
    update_voice_status: bool,
) {
    let _panel_guard = sessions.lock_panel().await;

    let Some(session) = sessions.get(guild_id).await else {
        return;
    };

    let Some(built) = build_live_panel_embed(guild_id, manager, sessions, guild_volumes).await
    else {
        return;
    };

    if update_voice_status {
        let voice_status = if built.is_paused {
            format!("❙❙ {}", built.title)
        } else {
            format!("▸ {}", built.title)
        };
        set_voice_status(http, session.voice_channel_id, &voice_status).await;
    }

    let components = control_buttons(
        built.is_paused,
        built.is_looping,
        built.lyrics_enabled,
        built.autoplay_enabled,
    );

    if let Some(msg_id) = session.panel_message_id {
        let edit = serenity::EditMessage::new()
            .embed(built.embed.clone())
            .components(components.clone());
        if session
            .text_channel_id
            .edit_message(http, msg_id, edit)
            .await
            .is_ok()
        {
            return;
        }
    }

    let create = serenity::CreateMessage::new()
        .embed(built.embed)
        .components(components);
    match session.text_channel_id.send_message(http, create).await {
        Ok(msg) => {
            sessions.set_panel_message(guild_id, msg.id).await;
        }
        Err(err) => {
            warn!(
                "Không thể gửi tin nhắn Panel tại kênh {}: {:?}",
                session.text_channel_id, err
            );
        }
    }
}

/// Khởi chạy tác vụ đồng bộ Lyric thời gian thực (chỉ chạy khi `lyrics_enabled == true`).
/// Chỉ edit Panel khi chuyển sang câu hát mới (tối đa ~2.2s/lần để tránh rate-limit Discord).
pub async fn spawn_lyric_sync_if_enabled(
    http: Arc<serenity::Http>,
    http_client: reqwest::Client,
    guild_id: serenity::GuildId,
    manager: Arc<Songbird>,
    sessions: GuildSessionRegistry,
    guild_volumes: GuildVolumeRegistry,
) {
    sessions.stop_lyric_task(guild_id).await;

    let Some(session) = sessions.get(guild_id).await else {
        return;
    };
    if !session.lyrics_enabled {
        return;
    }

    let Some(call_lock) = manager.get(guild_id) else {
        return;
    };
    let current = {
        let call = call_lock.lock().await;
        call.queue().current()
    };
    let Some(handle) = current else {
        return;
    };

    let track_uuid = handle.uuid();
    let meta = handle.data::<TrackMeta>().clone();

    sessions
        .set_lyric_state(
            guild_id,
            Some(lyrics::format_status_block(
                "··· Chờ em chút xíu, em đang lật tìm lời bài hát nè ···",
            )),
            None,
        )
        .await;

    let task_sessions = sessions.clone();
    let task = tokio::spawn(async move {
        let fetched = lyrics::fetch_lyrics(
            &http_client,
            &meta.title,
            meta.artist.as_deref(),
            meta.duration,
        )
        .await;

        // Kiểm tra bài hát vẫn còn đang phát đúng track này không
        let still_same_track = || async {
            let Some(cl) = manager.get(guild_id) else {
                return false;
            };
            let call = cl.lock().await;
            call.queue()
                .current()
                .map(|t| t.uuid() == track_uuid)
                .unwrap_or(false)
        };

        if !still_same_track().await {
            return;
        }

        match fetched {
            TrackLyrics::NotFound => {
                task_sessions
                    .set_lyric_state(
                        guild_id,
                        Some(lyrics::format_status_block(
                            "Em tìm khắp các nguồn mà chưa thấy lời đồng bộ cho bài này rồi...",
                        )),
                        None,
                    )
                    .await;
                sync_panel_and_status(&http, guild_id, &manager, &task_sessions, &guild_volumes, false)
                    .await;
            }
            TrackLyrics::Plain(lines) => {
                let text = lyrics::format_plain_block(&lines);
                task_sessions
                    .set_lyric_state(guild_id, Some(text), None)
                    .await;
                sync_panel_and_status(&http, guild_id, &manager, &task_sessions, &guild_volumes, false)
                    .await;
            }
            TrackLyrics::Synced(lrc_lines) => {
                let mut last_idx: Option<usize> = None;
                let mut first_rendered = false;
                let mut last_edit = Instant::now() - Duration::from_secs(10);

                loop {
                    let Some(s) = task_sessions.get(guild_id).await else {
                        break;
                    };
                    if !s.lyrics_enabled {
                        break;
                    }
                    if !still_same_track().await {
                        break;
                    }

                    let info = match handle.get_info().await {
                        Ok(i) => i,
                        Err(_) => break,
                    };

                    if info.playing == PlayMode::End || info.playing == PlayMode::Stop {
                        break;
                    }

                    if info.playing == PlayMode::Play {
                        let effective_pos = meta.start_offset + info.position;
                        let (idx, rendered) =
                            lyrics::render_synced_window(&lrc_lines, effective_pos);
                        let changed = !first_rendered || idx != last_idx;

                        if changed && last_edit.elapsed() >= Duration::from_millis(2200) {
                            first_rendered = true;
                            last_idx = idx;
                            last_edit = Instant::now();
                            task_sessions
                                .set_lyric_state(guild_id, Some(rendered), Some(effective_pos))
                                .await;
                            sync_panel_and_status(
                                &http,
                                guild_id,
                                &manager,
                                &task_sessions,
                                &guild_volumes,
                                false,
                            )
                            .await;
                        }
                    }

                    let sleep_ms = if info.playing == PlayMode::Play {
                        900
                    } else {
                        1800
                    };
                    tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                }
            }
        }
    });

    sessions.set_lyric_task(guild_id, task.abort_handle()).await;
}

/// Cập nhật trạng thái khi hết hàng đợi (chờ bài mới trước khi tự rời kênh).
pub async fn mark_queue_idle(
    http: &Arc<serenity::Http>,
    guild_id: serenity::GuildId,
    sessions: &GuildSessionRegistry,
) {
    sessions.stop_lyric_task(guild_id).await;
    sessions.stop_sponsorblock_task(guild_id).await;
    sessions.stop_crossfade_task(guild_id).await;
    let _panel_guard = sessions.lock_panel().await;

    let Some(session) = sessions.get(guild_id).await else {
        return;
    };

    set_voice_status(http, session.voice_channel_id, "··· Hết nhạc rồi — gọi em bật tiếp nha").await;

    if let Some(msg_id) = session.panel_message_id {
        let embed = serenity::CreateEmbed::new()
            .author(serenity::CreateEmbedAuthor::new("QUEUE ENDED").icon_url(ICON_AUDIO_WAVE))
            .description("Hàng đợi hết nhạc mất rồi... Anh dùng `/play` chọn thêm bài mới đi nha, không lát nữa buồn quá em tự rời kênh đó.")
            .color(0x5865F2);
        let edit = serenity::EditMessage::new()
            .embed(embed)
            .components(vec![]);
        let _ = session.text_channel_id.edit_message(http, msg_id, edit).await;
    }
}

/// Dọn dẹp khi bot rời kênh voice: xóa trạng thái kênh voice + edit Panel sang trạng thái đã dừng.
pub async fn close_session_panel(
    http: &Arc<serenity::Http>,
    guild_id: serenity::GuildId,
    sessions: &GuildSessionRegistry,
    reason: &str,
) {
    let _panel_guard = sessions.lock_panel().await;

    let Some(session) = sessions.remove(guild_id).await else {
        return;
    };

    set_voice_status(http, session.voice_channel_id, "").await;

    if let Some(msg_id) = session.panel_message_id {
        let embed = serenity::CreateEmbed::new()
            .author(serenity::CreateEmbedAuthor::new("DISCONNECTED").icon_url(ICON_AUDIO_WAVE))
            .description(reason)
            .color(0x4E5058);
        let edit = serenity::EditMessage::new()
            .embed(embed)
            .components(vec![]);
        let _ = session.text_channel_id.edit_message(http, msg_id, edit).await;
    }
}
