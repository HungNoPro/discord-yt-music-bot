use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use rand::seq::SliceRandom;
use songbird::driver::Bitrate;
use songbird::input::cached::Compressed;
use songbird::input::{Compose, Input, YoutubeDl};
use songbird::tracks::{PlayMode, Track};
use songbird::{Event, TrackEvent};
use tokio::process::Command;
use tracing::{info, warn};

use crate::crossfade as cf;
use crate::events::{TrackEndNotifier, TrackErrorNotifier, TrackPauseNotifier, TrackPlayNotifier};
use crate::ffmpeg_source::FfmpegYtdlSource;
use crate::lyrics::url_encode;
use crate::panel;
use crate::sponsorblock as sb;
use crate::spotify::{self, YtmLazySearchSource};
use crate::state::{
    Context, Data, Error, TrackMeta, ICON_AUDIO_WAVE, ICON_SOUNDCLOUD, ICON_SPOTIFY, ICON_YOUTUBE,
    ICON_YT_MUSIC,
};

const MAX_PLAYLIST_TRACKS: usize = 50;

/// Nguồn tìm kiếm khi gõ tên bài hát trong `/play`.
#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum SearchSource {
    #[name = "Bản đĩa nhạc (YouTube Music)"]
    YouTubeMusic,
    #[name = "SoundCloud"]
    SoundCloud,
    #[name = "YouTube thường"]
    YouTube,
}

pub const BTN_PREV: &str = "music_previous";
pub const BTN_PAUSE_RESUME: &str = "music_pause_resume";
pub const BTN_SKIP: &str = "music_skip";
pub const BTN_LOOP: &str = "music_loop";
pub const BTN_SHUFFLE: &str = "music_shuffle";
pub const BTN_STOP: &str = "music_stop";
pub const BTN_LYRICS: &str = "music_lyrics";
pub const BTN_AUTOPLAY: &str = "music_autoplay";
pub const BTN_QUEUE: &str = "music_queue";

/// Gửi thông báo ở chế độ ẩn (chỉ mình người ra lệnh thấy) để tránh làm trôi kênh chat.
async fn reply_ephemeral(ctx: Context<'_>, msg: impl Into<String>) -> Result<(), Error> {
    ctx.send(
        poise::CreateReply::default()
            .content(msg.into())
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// Tạo 2 hàng nút bấm tối giản bằng ký tự typographic đơn sắc (không dùng emoji mặc định).
pub fn control_buttons(
    is_paused: bool,
    is_looping: bool,
    lyrics_enabled: bool,
    autoplay_enabled: bool,
) -> Vec<serenity::CreateActionRow> {
    let pause_label = if is_paused { "▸ Tiếp tục" } else { "❙❙ Tạm dừng" };

    let row1 = serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new(BTN_PREV)
            .label("« Bài trước")
            .style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(BTN_PAUSE_RESUME)
            .label(pause_label)
            .style(if is_paused {
                serenity::ButtonStyle::Success
            } else {
                serenity::ButtonStyle::Secondary
            }),
        serenity::CreateButton::new(BTN_SKIP)
            .label("» Bỏ qua")
            .style(serenity::ButtonStyle::Primary),
        serenity::CreateButton::new(BTN_LOOP)
            .label(if is_looping { "↻ Lặp: Bật" } else { "↻ Lặp bài" })
            .style(if is_looping {
                serenity::ButtonStyle::Primary
            } else {
                serenity::ButtonStyle::Secondary
            }),
        serenity::CreateButton::new(BTN_STOP)
            .label("■ Dừng")
            .style(serenity::ButtonStyle::Danger),
    ]);

    let row2 = serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new(BTN_SHUFFLE)
            .label("⇄ Xáo trộn")
            .style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(BTN_LYRICS)
            .label(if lyrics_enabled {
                "✦ Lyrics: Bật"
            } else {
                "✦ Lyrics"
            })
            .style(if lyrics_enabled {
                serenity::ButtonStyle::Success
            } else {
                serenity::ButtonStyle::Secondary
            }),
        serenity::CreateButton::new(BTN_AUTOPLAY)
            .label(if autoplay_enabled {
                "∞ Autoplay: Bật"
            } else {
                "∞ Autoplay"
            })
            .style(if autoplay_enabled {
                serenity::ButtonStyle::Success
            } else {
                serenity::ButtonStyle::Secondary
            }),
        serenity::CreateButton::new(BTN_QUEUE)
            .label("≡ Hàng đợi")
            .style(serenity::ButtonStyle::Secondary),
    ]);

    vec![row1, row2]
}

/// Dựng Embed danh sách hàng đợi (dùng chung cho `/queue` và nút `≡ Hàng đợi`).
fn build_queue_embed(tracks: &[songbird::tracks::TrackHandle]) -> serenity::CreateEmbed {
    let current_meta = tracks[0].data::<TrackMeta>();
    let mut description = format!(
        "**▸ Đang phát**\n[{}]({})  •  `{}`  •  *{}*\n",
        current_meta.title,
        current_meta.source_url,
        current_meta.formatted_duration(),
        current_meta.requester
    );

    if tracks.len() > 1 {
        description.push_str("\n**» Sắp phát**\n");
        for (idx, handle) in tracks.iter().enumerate().skip(1).take(12) {
            let meta = handle.data::<TrackMeta>();
            description.push_str(&format!(
                "`{idx:02}`  [{}]({})  •  `{}`  •  *{}*\n",
                meta.title,
                meta.source_url,
                meta.formatted_duration(),
                meta.requester
            ));
        }
        if tracks.len() > 13 {
            description.push_str(&format!("\n*Còn thêm {} bài nữa đang đợi tới lượt nha.*", tracks.len() - 13));
        }
    } else {
        description.push_str("\n*Chưa có bài nào tiếp theo đâu, anh thêm nhạc đi nha!*");
    }

    serenity::CreateEmbed::new()
        .author(
            serenity::CreateEmbedAuthor::new(format!("QUEUE  •  {} BÀI", tracks.len()))
                .icon_url(ICON_AUDIO_WAVE),
        )
        .description(description)
        .color(0x5865F2)
}

/// Nạp sẵn bản nén Opus của bài hát đang lặp vào RAM (`Compressed`, ~3 MB) chạy ngầm 1 lần duy nhất
/// để mọi lần lặp tiếp theo khởi chạy 0ms từ RAM, không tải lại mạng và hỗ trợ trọn vẹn Crossfade!
pub fn spawn_loop_cache_prefetch(
    http_client: reqwest::Client,
    guild_id: serenity::GuildId,
    source_url: String,
    sessions: crate::state::GuildSessionRegistry,
) {
    tokio::spawn(async move {
        if !sessions.try_begin_loop_prefetch(guild_id, &source_url).await {
            return;
        }
        let _heavy_guard = sessions.lock_heavy_task().await;
        let input: Input = if is_soundcloud_url(&source_url) {
            FfmpegYtdlSource::new(source_url.clone()).into()
        } else {
            YoutubeDl::new(http_client, source_url.clone()).into()
        };
        match Compressed::new(input, Bitrate::Bits(128_000)).await {
            Ok(cached) => {
                sessions.set_loop_cache(guild_id, source_url, cached).await;
                info!("Đã lưu bài lặp vào RAM Cache (Opus 128k) cho guild {}.", guild_id);
            }
            Err(err) => {
                sessions.finish_loop_prefetch(guild_id, &source_url).await;
                warn!("Không thể nạp RAM Cache cho bài lặp tại guild {}: {:?}", guild_id, err);
            }
        }
    });
}

/// Helper dựng lại Input từ `TrackMeta` đã lưu để phát lại bài trước đó (hoặc giữ lại bài hiện tại).
fn build_input_from_meta(http_client: &reqwest::Client, meta: &TrackMeta) -> Input {
    if is_soundcloud_url(&meta.source_url) {
        FfmpegYtdlSource::new(meta.source_url.clone()).into()
    } else {
        YoutubeDl::new(http_client.clone(), meta.source_url.clone()).into()
    }
}

/// Chuyển về bài hát vừa nghe trước đó, đồng thời giữ lại bài hiện tại ngay vị trí tiếp theo trong hàng đợi.
async fn play_previous_track(
    guild_id: serenity::GuildId,
    call_lock: &Arc<tokio::sync::Mutex<songbird::Call>>,
    data: &Data,
) -> Result<String, String> {
    let Some(mut prev_meta) = data.sessions.pop_previous_track(guild_id).await else {
        return Err("Đây là bài đầu tiên rồi anh ơi, chưa có bài trước đó để quay lại nha!".to_string());
    };
    data.sessions.clear_loop_cache(guild_id).await;
    prev_meta.start_offset = Duration::ZERO;
    prev_meta.retried_with_ffmpeg = false;

    let vol = data.guild_volumes.get(guild_id).await;
    let prev_title = prev_meta.title.clone();
    let prev_preload = prev_meta
        .duration
        .map(|d| d.saturating_sub(Duration::from_secs(10)));
    let prev_input = build_input_from_meta(&data.http_client, &prev_meta);
    let prev_track = Track::new_with_data(prev_input, Arc::new(prev_meta)).volume(vol);

    let mut call = call_lock.lock().await;
    let current_meta_opt = call.queue().current().map(|t| {
        let mut m = (*t.data::<TrackMeta>()).clone();
        m.start_offset = Duration::ZERO;
        m.retried_with_ffmpeg = false;
        m
    });

    if let Some(cur_meta) = current_meta_opt {
        let cur_preload = cur_meta
            .duration
            .map(|d| d.saturating_sub(Duration::from_secs(10)));
        let cur_input = build_input_from_meta(&data.http_client, &cur_meta);
        let cur_track = Track::new_with_data(cur_input, Arc::new(cur_meta)).volume(vol);

        // Chèn bài trước vào vị trí #1 và đẩy bài đang nghe sang vị trí #2 rồi skip để phát ngay bài trước!
        call.enqueue_with_preload(prev_track, prev_preload);
        call.queue().modify_queue(|q| {
            if q.len() >= 2 {
                if let Some(t) = q.pop_back() {
                    q.insert(1, t);
                }
            }
        });
        call.enqueue_with_preload(cur_track, cur_preload);
        call.queue().modify_queue(|q| {
            if q.len() >= 3 {
                if let Some(t) = q.pop_back() {
                    q.insert(2, t);
                }
            }
        });
        let _ = call.queue().skip();
    } else {
        call.enqueue_with_preload(prev_track, prev_preload);
    }

    Ok(format!("« Em quay lại bài **{prev_title}** cho anh rồi nha!"))
}

/// Xử lý sự kiện khi người dùng nhấn các nút bấm điều khiển dưới Panel.
pub async fn handle_button(
    ctx: &serenity::Context,
    comp: &serenity::ComponentInteraction,
    data: &Data,
) {
    let custom_id = comp.data.custom_id.as_str();
    if !matches!(
        custom_id,
        BTN_PREV
            | BTN_PAUSE_RESUME
            | BTN_SKIP
            | BTN_LOOP
            | BTN_SHUFFLE
            | BTN_STOP
            | BTN_LYRICS
            | BTN_AUTOPLAY
            | BTN_QUEUE
    ) {
        return;
    }

    let Some(guild_id) = comp.guild_id else {
        return;
    };

    let Some(manager) = songbird::get(ctx).await else {
        return;
    };

    // Nút xem hàng đợi -> trả Embed danh sách hàng đợi ở chế độ ẩn
    if custom_id == BTN_QUEUE {
        let Some(call_lock) = manager.get(guild_id) else {
            let _ = comp
                .create_response(
                    ctx,
                    serenity::CreateInteractionResponse::Message(
                        serenity::CreateInteractionResponseMessage::new()
                            .content("Em hiện chưa ở trong kênh voice nào cả, anh gọi `/play` đi rồi em vào liền!")
                            .ephemeral(true),
                    ),
                )
                .await;
            return;
        };
        let tracks = {
            let call = call_lock.lock().await;
            call.queue().current_queue()
        };
        let msg = if tracks.is_empty() {
            serenity::CreateInteractionResponseMessage::new()
                .content("Hàng đợi đang trống trơn nè anh, thả vài bài vào nghe chung đi!")
                .ephemeral(true)
        } else {
            serenity::CreateInteractionResponseMessage::new()
                .embed(build_queue_embed(&tracks))
                .ephemeral(true)
        };
        let _ = comp
            .create_response(ctx, serenity::CreateInteractionResponse::Message(msg))
            .await;
        return;
    }

    let mut need_sync_panel = false;
    let mut need_voice_status = false;

    let reply_text = match manager.get(guild_id) {
        None => "Em hiện chưa ở trong kênh voice nào cả, anh gọi `/play` đi nha!".to_string(),
        Some(call_lock) => match custom_id {
            BTN_PREV => match play_previous_track(guild_id, &call_lock, data).await {
                Ok(msg) => msg,
                Err(msg) => msg,
            },
            BTN_PAUSE_RESUME => {
                let call = call_lock.lock().await;
                if let Some(current) = call.queue().current() {
                    let is_paused = current
                        .get_info()
                        .await
                        .map(|info| info.playing == PlayMode::Pause)
                        .unwrap_or(false);
                    if is_paused {
                        match call.queue().resume() {
                            Ok(()) => {
                                need_sync_panel = true;
                                need_voice_status = true;
                                "▸ Em cho nhạc chạy tiếp rồi nè, nghe tiếp thôi anh!".to_string()
                            }
                            Err(e) => format!("Ủa em không bấm tiếp tục được: {e}"),
                        }
                    } else {
                        match call.queue().pause() {
                            Ok(()) => {
                                need_sync_panel = true;
                                need_voice_status = true;
                                "❙❙ Em tạm dừng nhạc lại cho anh nghỉ xíu rồi nha.".to_string()
                            }
                            Err(e) => format!("Ủa em không tạm dừng được: {e}"),
                        }
                    }
                } else {
                    "Hiện chưa có bài nào đang phát đâu anh ơi.".to_string()
                }
            }
            BTN_SKIP => {
                let call = call_lock.lock().await;
                if call.queue().is_empty() {
                    "Hết bài để bỏ qua mất rồi anh ơi.".to_string()
                } else {
                    let title = call
                        .queue()
                        .current()
                        .map(|t| t.data::<TrackMeta>().title.clone())
                        .unwrap_or_else(|| "Bài hát hiện tại".to_string());
                    match call.queue().skip() {
                        Ok(()) => format!("» Em cho qua bài **{title}** rồi nha, sang bài mới thôi!"),
                        Err(e) => format!("Ủa em không bỏ qua được: {e}"),
                    }
                }
            }
            BTN_LOOP => {
                let current_url = {
                    let call = call_lock.lock().await;
                    call.queue()
                        .current()
                        .map(|t| t.data::<TrackMeta>().source_url.clone())
                };
                if let Some(url) = current_url {
                    let enabled = data.sessions.toggle_loop(guild_id).await;
                    need_sync_panel = true;
                    if enabled {
                        spawn_loop_cache_prefetch(
                            data.http_client.clone(),
                            guild_id,
                            url,
                            data.sessions.clone(),
                        );
                        cf::spawn_watcher_if_enabled(
                            Arc::clone(&ctx.http),
                            data.http_client.clone(),
                            guild_id,
                            Arc::clone(&manager),
                            data.sessions.clone(),
                            data.guild_volumes.clone(),
                        )
                        .await;
                        "↻ Em **BẬT** lặp vô hạn bài này rồi nhé — nghiện bài này lắm phải không?".to_string()
                    } else {
                        "↻ Em **TẮT** lặp bài rồi nha, nghe xong sẽ sang bài kế tiếp.".to_string()
                    }
                } else {
                    "Hiện chưa có bài nào đang phát để lặp đâu anh.".to_string()
                }
            }
            BTN_SHUFFLE => {
                let call = call_lock.lock().await;
                let total = call.queue().len();
                if total <= 2 {
                    "Cần ít nhất 2 bài đang chờ thì em mới xáo trộn cho anh được nha!".to_string()
                } else {
                    call.queue().modify_queue(|q| {
                        let slice = q.make_contiguous();
                        let mut rng = rand::thread_rng();
                        slice[1..].shuffle(&mut rng);
                    });
                    need_sync_panel = true;
                    format!("⇄ Em vừa xáo trộn **{}** bài sắp phát rồi đó, nghe cho bất ngờ nha!", total - 1)
                }
            }
            BTN_LYRICS => {
                let enabled = data.sessions.toggle_lyrics(guild_id).await;
                if enabled {
                    panel::spawn_lyric_sync_if_enabled(
                        Arc::clone(&ctx.http),
                        data.http_client.clone(),
                        guild_id,
                        Arc::clone(&manager),
                        data.sessions.clone(),
                        data.guild_volumes.clone(),
                    )
                    .await;
                    need_sync_panel = true;
                    "✦ Em **BẬT** lời bài hát thời gian thực ngay trên Panel rồi nè, hát theo cùng em đi!".to_string()
                } else {
                    data.sessions.stop_lyric_task(guild_id).await;
                    need_sync_panel = true;
                    "✦ Em **TẮT** lời bài hát cho gọn Panel rồi nha.".to_string()
                }
            }
            BTN_AUTOPLAY => {
                let enabled = data.sessions.toggle_autoplay(guild_id).await;
                need_sync_panel = true;
                if enabled {
                    "∞ Em **BẬT** Autoplay rồi nhé — hết hàng đợi em tự chọn bài hợp gu bật tiếp cho anh nghe!"
                        .to_string()
                } else {
                    "∞ Em **TẮT** Autoplay rồi nha.".to_string()
                }
            }
            BTN_STOP => {
                data.idle_timers.cancel(guild_id).await;
                {
                    let mut call = call_lock.lock().await;
                    call.queue().stop();
                    call.stop();
                }
                panel::close_session_panel(
                    &ctx.http,
                    guild_id,
                    &data.sessions,
                    "Em đã dừng nhạc, dọn sạch hàng đợi và rời kênh voice rồi nhé. Lúc nào muốn nghe lại cứ gọi em!",
                )
                .await;
                match manager.leave(guild_id).await {
                    Ok(()) => "■ Em dừng nhạc, dọn hàng đợi rồi rời kênh đây ạ. Gặp lại anh sau nha!".to_string(),
                    Err(e) => format!("Ủa em bị vướng lúc rời kênh: {e}"),
                }
            }
            _ => unreachable!(),
        },
    };

    if need_sync_panel {
        panel::sync_panel_and_status(
            &ctx.http,
            guild_id,
            &manager,
            &data.sessions,
            &data.guild_volumes,
            need_voice_status,
        )
        .await;
    }

    let response = serenity::CreateInteractionResponse::Message(
        serenity::CreateInteractionResponseMessage::new()
            .content(reply_text)
            .ephemeral(true),
    );
    if let Err(err) = comp.create_response(ctx, response).await {
        warn!("Không thể phản hồi nút bấm '{}': {:?}", custom_id, err);
    }
}

/// Kiểm tra kênh voice mục tiêu trước khi defer:
/// - Người gọi lệnh BẮT BUỘC phải đang ở trong một kênh Voice.
/// - Nếu bot đã ở sẵn trong 1 kênh Voice của server: người gọi lệnh PHẢI ở CÙNG kênh Voice với bot.
/// - Nếu bot chưa vào kênh nào: kiểm tra quyền View/Connect/Speak của bot tại kênh của người gọi lệnh.
async fn validate_voice_target(
    ctx: Context<'_>,
) -> Result<(serenity::GuildId, serenity::ChannelId), String> {
    let guild_id = ctx
        .guild_id()
        .ok_or_else(|| "Lệnh này chỉ dùng được trong server.".to_string())?;

    let (user_channel_id, missing_perms_err) = {
        let guild = ctx
            .guild()
            .ok_or_else(|| "Không tìm thấy thông tin server trong bộ đệm.".to_string())?;

        let channel_id = guild
            .voice_states
            .get(&ctx.author().id)
            .and_then(|vs| vs.channel_id)
            .ok_or_else(|| "Anh vào kênh Voice trước đi rồi em nhảy vào bật nhạc cho nghe nha!".to_string())?;

        let bot_id = ctx.cache().current_user().id;
        let perms_err = if let (Some(channel), Some(bot_member)) =
            (guild.channels.get(&channel_id), guild.members.get(&bot_id))
        {
            let perms = guild.user_permissions_in(channel, bot_member);
            let mut missing = Vec::new();
            if !perms.view_channel() {
                missing.push("View Channel");
            }
            if !perms.connect() {
                missing.push("Connect");
            }
            if !perms.speak() {
                missing.push("Speak");
            }
            if !missing.is_empty() {
                Some(format!(
                    "Bot thiếu quyền **{}** trong kênh voice **{}**. Hãy cấp quyền cho bot trong cài đặt kênh hoặc vai trò rồi thử lại!",
                    missing.join(", "),
                    channel.name
                ))
            } else {
                None
            }
        } else {
            None
        };

        (channel_id, perms_err)
    };

    if let Some(manager) = songbird::get(ctx.serenity_context()).await {
        if let Some(existing) = manager.get(guild_id) {
            let current_chan = {
                let call = existing.lock().await;
                call.current_channel()
                    .map(|c| serenity::ChannelId::new(c.0.get()))
            };
            if let Some(bot_chan) = current_chan {
                if bot_chan != user_channel_id {
                    return Err(
                        "Anh sang **cùng kênh Voice với em** đi, ngồi khác phòng là em không nhận thêm bài đâu đó!"
                            .to_string(),
                    );
                }
                return Ok((guild_id, bot_chan));
            }
        }
    }

    if let Some(err) = missing_perms_err {
        return Err(err);
    }

    Ok((guild_id, user_channel_id))
}

/// Tham gia kênh voice, tự động dọn dẹp trạng thái treo và thử lại 1 lần nếu Discord gateway timeout.
async fn join_with_retry(
    manager: &Arc<songbird::Songbird>,
    guild_id: serenity::GuildId,
    channel_id: serenity::ChannelId,
) -> Result<Arc<tokio::sync::Mutex<songbird::Call>>, String> {
    match manager.join(guild_id, channel_id).await {
        Ok(call) => Ok(call),
        Err(first_err) => {
            warn!(
                "Lần đầu join voice guild {} channel {} thất bại: {:?}. Đang dọn trạng thái và thử lại...",
                guild_id, channel_id, first_err
            );

            if first_err.should_leave_server() {
                let _ = manager.remove(guild_id).await;
                tokio::time::sleep(Duration::from_millis(600)).await;

                match manager.join(guild_id, channel_id).await {
                    Ok(call) => return Ok(call),
                    Err(retry_err) => {
                        let _ = manager.remove(guild_id).await;
                        return Err(format!(
                            "Không thể tham gia kênh voice (Discord không phản hồi): {retry_err}. Kiểm tra lại quyền View Channel + Connect + Speak của bot."
                        ));
                    }
                }
            }

            let _ = manager.remove(guild_id).await;
            Err(format!("Không thể tham gia kênh voice: {first_err}"))
        }
    }
}

/// Đảm bảo bot đã vào kênh voice, lưu phiên Panel, đặt trạng thái kênh và gắn các EventHandler.
async fn ensure_voice_connection(
    ctx: Context<'_>,
    guild_id: serenity::GuildId,
    channel_id: serenity::ChannelId,
) -> Result<(Arc<songbird::Songbird>, Arc<tokio::sync::Mutex<songbird::Call>>), String> {
    let manager = songbird::get(ctx.serenity_context())
        .await
        .ok_or_else(|| "Songbird chưa được khởi tạo.".to_string())?;

    let mut need_attach_events = true;

    let call_lock = if let Some(existing) = manager.get(guild_id) {
        let current_chan = {
            let call = existing.lock().await;
            call.current_channel().map(|c| c.0.get())
        };
        if current_chan == Some(channel_id.get()) {
            need_attach_events = false;
            existing
        } else {
            join_with_retry(&manager, guild_id, channel_id).await?
        }
    } else {
        join_with_retry(&manager, guild_id, channel_id).await?
    };

    ctx.data()
        .sessions
        .upsert(guild_id, ctx.channel_id(), channel_id)
        .await;

    if need_attach_events {
        let http = Arc::clone(&ctx.serenity_context().http);
        let http_bg = Arc::clone(&http);
        tokio::spawn(async move {
            panel::set_voice_status(&http_bg, channel_id, "▸ Em vừa vào phòng — đang bật nhạc nha...").await;
        });

        let mut call = call_lock.lock().await;
        call.remove_all_global_events();
        call.add_global_event(
            Event::Track(TrackEvent::End),
            TrackEndNotifier {
                guild_id,
                http: Arc::clone(&http),
                http_client: ctx.data().http_client.clone(),
                manager: Arc::clone(&manager),
                idle_timers: ctx.data().idle_timers.clone(),
                guild_volumes: ctx.data().guild_volumes.clone(),
                sessions: ctx.data().sessions.clone(),
                idle_timeout: ctx.data().idle_timeout,
            },
        );
        call.add_global_event(
            Event::Track(TrackEvent::Play),
            TrackPlayNotifier {
                guild_id,
                http: Arc::clone(&http),
                http_client: ctx.data().http_client.clone(),
                manager: Arc::clone(&manager),
                idle_timers: ctx.data().idle_timers.clone(),
                guild_volumes: ctx.data().guild_volumes.clone(),
                sessions: ctx.data().sessions.clone(),
            },
        );
        call.add_global_event(
            Event::Track(TrackEvent::Pause),
            TrackPauseNotifier {
                guild_id,
                http: Arc::clone(&http),
                manager: Arc::clone(&manager),
                guild_volumes: ctx.data().guild_volumes.clone(),
                sessions: ctx.data().sessions.clone(),
            },
        );
        call.add_global_event(
            Event::Track(TrackEvent::Error),
            TrackErrorNotifier {
                guild_id,
                http,
                manager: Arc::clone(&manager),
                idle_timers: ctx.data().idle_timers.clone(),
                sessions: ctx.data().sessions.clone(),
                owner_id: ctx.data().owner_id,
            },
        );
    }

    Ok((manager, call_lock))
}

/// Thông tin bài hát lấy tức thì từ JSON YouTube Music (~0.4s), giúp bỏ qua 1 lần gọi `yt-dlp` dư thừa!
pub(crate) struct YtmTrackInfo {
    pub url: String,
    pub title: String,
    pub artist: Option<String>,
    pub duration: Option<Duration>,
    pub thumbnail: Option<String>,
}

fn parse_clock_duration(text: &str) -> Option<Duration> {
    let parts: Vec<u64> = text
        .trim()
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [m, s] => Some(Duration::from_secs(m * 60 + s)),
        [h, m, s] => Some(Duration::from_secs(h * 3600 + m * 60 + s)),
        _ => None,
    }
}

/// Đệ quy tìm `musicResponsiveListItemRenderer` đầu tiên có `videoId` và bóc luôn tên, ca sĩ, thời lượng, ảnh bìa.
fn find_first_ytm_track(val: &serde_json::Value) -> Option<YtmTrackInfo> {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(item) = map.get("musicResponsiveListItemRenderer") {
                if let Some(vid) = item
                    .pointer("/playlistItemData/videoId")
                    .and_then(|v| v.as_str())
                {
                    if vid.len() == 11 {
                        let title = item
                            .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();

                        let mut artist = None;
                        let mut duration = None;
                        if let Some(runs) = item
                            .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text/runs")
                            .and_then(|v| v.as_array())
                        {
                            for run in runs {
                                let Some(t) = run.get("text").and_then(|v| v.as_str()) else {
                                    continue;
                                };
                                let trimmed = t.trim();
                                if trimmed.is_empty() || trimmed == "•" || trimmed == "Bài hát" || trimmed == "Song" {
                                    continue;
                                }
                                if let Some(d) = parse_clock_duration(trimmed) {
                                    duration = Some(d);
                                } else if artist.is_none() {
                                    artist = Some(trimmed.to_string());
                                }
                            }
                        }

                        let thumbnail = item
                            .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                            .and_then(|v| v.as_array())
                            .and_then(|arr| arr.last())
                            .and_then(|t| t.get("url"))
                            .and_then(|v| v.as_str())
                            .map(ToOwned::to_owned);

                        return Some(YtmTrackInfo {
                            url: format!("https://www.youtube.com/watch?v={vid}"),
                            title,
                            artist,
                            duration,
                            thumbnail,
                        });
                    }
                }
            }
            for child in map.values() {
                if let Some(found) = find_first_ytm_track(child) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(arr) => {
            for child in arr {
                if let Some(found) = find_first_ytm_track(child) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Tìm kiếm bản đĩa nhạc chính thức (Songs / Art Track) trên YouTube Music kèm metadata tức thì.
pub(crate) async fn search_youtube_music_song(
    http_client: &reqwest::Client,
    query: &str,
) -> Option<YtmTrackInfo> {
    let payload = serde_json::json!({
        "context": {
            "client": {
                "clientName": "WEB_REMIX",
                "clientVersion": "1.20260101.01.00",
                "hl": "vi",
                "gl": "VN"
            }
        },
        "query": query,
        "params": "EgWKAQIIAWoKEAMQBBAJEAoQBQ=="
    });

    let resp = http_client
        .post("https://music.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Origin", "https://music.youtube.com")
        .header("Referer", "https://music.youtube.com/")
        .timeout(Duration::from_secs(5))
        .body(payload.to_string())
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }

    let body_text = resp.text().await.ok()?;
    let json: serde_json::Value = serde_json::from_str(&body_text).ok()?;
    find_first_ytm_track(&json)
}

struct YouTubeFastMeta {
    title: String,
    artist: Option<String>,
    thumbnail: Option<String>,
    duration: Option<Duration>,
    is_live: bool,
}

/// Lấy nhanh đầy đủ metadata (tên, kênh, ảnh bìa, **thời lượng thật**, trạng thái live) cho link YouTube trực tiếp
/// qua InnerTube Player API (~300–500ms), dự phòng bằng oEmbed nếu cần — tránh chạy `yt-dlp` 2 lần và không bao giờ báo nhầm `Live`!
async fn fetch_youtube_fast_meta(
    http_client: &reqwest::Client,
    url: &str,
) -> Option<YouTubeFastMeta> {
    if let Some(video_id) = sb::extract_youtube_video_id(url) {
        let payload = serde_json::json!({
            "videoId": video_id,
            "context": {
                "client": {
                    "clientName": "WEB",
                    "clientVersion": "2.20250201.00.00",
                    "hl": "vi",
                    "gl": "VN"
                }
            }
        });

        if let Ok(resp) = http_client
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Origin", "https://www.youtube.com")
            .header("Referer", "https://www.youtube.com/")
            .timeout(Duration::from_secs(4))
            .body(payload.to_string())
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.text().await {
                    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) {
                        if let Some(details) = json.get("videoDetails") {
                            let title = details
                                .get("title")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .unwrap_or("")
                                .to_string();
                            if !title.is_empty() {
                                let artist = details
                                    .get("author")
                                    .and_then(|v| v.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned);
                                let length_secs = details
                                    .get("lengthSeconds")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| s.parse::<u64>().ok())
                                    .or_else(|| {
                                        details.get("lengthSeconds").and_then(|v| v.as_u64())
                                    });
                                let is_live_flag = details
                                    .get("isLive")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                let is_live_content = details
                                    .get("isLiveContent")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);

                                let (duration, is_live) = match length_secs {
                                    Some(secs) if secs > 0 && !is_live_flag => {
                                        (Some(Duration::from_secs(secs)), false)
                                    }
                                    _ if is_live_flag || is_live_content => (None, true),
                                    _ => (None, false),
                                };

                                let thumbnail = details
                                    .pointer("/thumbnail/thumbnails")
                                    .and_then(|v| v.as_array())
                                    .and_then(|arr| arr.last())
                                    .and_then(|t| t.get("url"))
                                    .and_then(|v| v.as_str())
                                    .map(ToOwned::to_owned)
                                    .or_else(|| {
                                        Some(format!(
                                            "https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"
                                        ))
                                    });

                                return Some(YouTubeFastMeta {
                                    title,
                                    artist,
                                    thumbnail,
                                    duration,
                                    is_live,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Dự phòng bằng YouTube oEmbed nếu InnerTube không trả về videoDetails
    let (title, artist, thumbnail) = fetch_youtube_oembed(http_client, url).await?;
    Some(YouTubeFastMeta {
        title,
        artist,
        thumbnail,
        duration: None,
        is_live: false,
    })
}

/// Lấy nhanh metadata cho link YouTube trực tiếp qua oEmbed (~150ms) làm phương án dự phòng.
async fn fetch_youtube_oembed(
    http_client: &reqwest::Client,
    url: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    let endpoint = format!(
        "https://www.youtube.com/oembed?url={}&format=json",
        url_encode(url)
    );
    let resp = http_client
        .get(&endpoint)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let title = json.get("title")?.as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }
    let author = json
        .get("author_name")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let thumb = json
        .get("thumbnail_url")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    Some((title, author, thumb))
}

fn is_youtube_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && (lower.contains("youtube.com/") || lower.contains("youtu.be/"))
}

/// Kiểm tra xem URL có thuộc SoundCloud hay không (kể cả link rút gọn `on.soundcloud.com`).
fn is_soundcloud_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && (lower.contains("soundcloud.com/") || lower.contains("snd.sc/"))
}

/// Kiểm tra xem URL có phải danh sách phát (YouTube Playlist/Mix hoặc SoundCloud Set).
fn is_playlist_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let is_yt_list = (lower.contains("youtube.com/") || lower.contains("youtu.be/"))
        && (lower.contains("?list=") || lower.contains("&list="));
    let is_sc_set = lower.contains("soundcloud.com/") && lower.contains("/sets/");
    is_yt_list || is_sc_set
}

struct PlaylistEntry {
    url: String,
    title: String,
    duration: Option<Duration>,
}

/// Trích xuất tối đa MAX_PLAYLIST_TRACKS bài hát (kèm tên & thời lượng) từ Playlist YouTube/Mix hoặc SoundCloud Set.
/// Dùng `--no-js-runtimes` + timeout 15s để đọc siêu nhanh (1–2s), không bao giờ bị treo Node.js V8 trên hosting!
async fn extract_playlist_entries(playlist_url: &str) -> Result<Vec<PlaylistEntry>, String> {
    info!("Đang đọc danh sách playlist: {}", playlist_url);
    let mut cmd = Command::new("yt-dlp");
    cmd.args([
        "--flat-playlist",
        "--yes-playlist",
        "--no-js-runtimes",
        "--ignore-errors",
        "--no-warnings",
        "--playlist-end",
        &MAX_PLAYLIST_TRACKS.to_string(),
        "--print",
        "%(url)s\t%(id)s\t%(title)s\t%(duration)s",
        playlist_url,
    ])
    .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "Em đọc playlist mãi chưa thấy phản hồi, anh thử lại hoặc gửi link bài lẻ nha!".to_string())?
        .map_err(|e| format!("Em không đọc được playlist này mất rồi: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("yt-dlp báo lỗi khi đọc playlist: {}", stderr.trim()));
    }

    let is_sc = is_soundcloud_url(playlist_url);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let entries: Vec<PlaylistEntry> = stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let raw_url = parts.next()?.trim();
            let id = parts.next().map(str::trim).unwrap_or("");
            let url = if raw_url.starts_with("http") {
                raw_url.to_string()
            } else if !is_sc && !id.is_empty() && id != "NA" {
                format!("https://www.youtube.com/watch?v={id}")
            } else {
                return None;
            };
            let raw_title = parts.next().map(str::trim).unwrap_or("");
            let title = if raw_title.is_empty() || raw_title == "NA" {
                url.clone()
            } else {
                raw_title.to_string()
            };
            let duration = parts
                .next()
                .map(str::trim)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|&secs| secs.is_finite() && secs >= 0.0)
                .map(|secs| Duration::from_secs(secs.round() as u64));

            Some(PlaylistEntry {
                url,
                title,
                duration,
            })
        })
        .collect();

    if entries.is_empty() {
        return Err("Playlist trống hoặc không thể truy cập.".to_string());
    }

    Ok(entries)
}

/// Phát nhạc từ YouTube, YouTube Music, SoundCloud, Spotify (link bài/playlist/mix hoặc tên bài hát).
#[poise::command(slash_command, guild_only)]
pub async fn play(
    ctx: Context<'_>,
    #[description = "Link YouTube/SoundCloud/Spotify hoặc tên bài hát"] query: String,
    #[description = "Nguồn tìm kiếm khi gõ tên bài hát (mặc định: Bản đĩa YouTube Music)"]
    source: Option<SearchSource>,
) -> Result<(), Error> {
    let (guild_id, channel_id) = match validate_voice_target(ctx).await {
        Ok(res) => res,
        Err(msg) => {
            reply_ephemeral(ctx, msg).await?;
            return Ok(());
        }
    };

    ctx.defer_ephemeral().await?;

    let (manager, call_lock) = match ensure_voice_connection(ctx, guild_id, channel_id).await {
        Ok(res) => res,
        Err(msg) => {
            reply_ephemeral(ctx, msg).await?;
            return Ok(());
        }
    };

    ctx.data().idle_timers.cancel(guild_id).await;
    let requester = ctx.author().display_name().to_string();
    let http_client = ctx.data().http_client.clone();
    let vol = ctx.data().guild_volumes.get(guild_id).await;

    // 1. Xử lý link Spotify (Track / Album / Playlist) -> tự động đối chiếu bản đĩa nhạc trên YouTube Music
    if spotify::is_spotify_url(&query) {
        let collection =
            match spotify::fetch_spotify_tracks(&http_client, &query, MAX_PLAYLIST_TRACKS).await {
                Ok(c) => c,
                Err(err) => {
                    reply_ephemeral(ctx, err).await?;
                    return Ok(());
                }
            };

        let count = collection.tracks.len();
        let first_title = collection.tracks[0].title.clone();
        let queue_pos_after = {
            let mut call = call_lock.lock().await;
            for sp_track in collection.tracks {
                let search_query = if sp_track.artist.is_empty() {
                    sp_track.title.clone()
                } else {
                    format!("{} {}", sp_track.title, sp_track.artist)
                };
                let input: Input =
                    YtmLazySearchSource::new(http_client.clone(), search_query).into();
                let meta = TrackMeta {
                    title: sp_track.title,
                    artist: if sp_track.artist.is_empty() {
                        None
                    } else {
                        Some(sp_track.artist)
                    },
                    source_url: query.clone(),
                    thumbnail: collection.thumbnail.clone(),
                    duration: sp_track.duration,
                    start_offset: Duration::ZERO,
                    is_live: false,
                    retried_with_ffmpeg: false,
                    requester: requester.clone(),
                    source_label: Some("Spotify  •  YouTube Music".to_string()),
                    source_icon: Some(ICON_SPOTIFY.to_string()),
                    accent_color: 0x1DB954,
                };
                let preload = meta
                    .duration
                    .map(|d| d.saturating_sub(Duration::from_secs(10)));
                let track = Track::new_with_data(input, Arc::new(meta)).volume(vol);
                call.enqueue_with_preload(track, preload);
            }
            call.queue().len()
        };

        let http_bg = Arc::clone(&ctx.serenity_context().http);
        let mgr_bg = Arc::clone(&manager);
        let sess_bg = ctx.data().sessions.clone();
        let vol_bg = ctx.data().guild_volumes.clone();
        tokio::spawn(async move {
            panel::sync_panel_and_status(&http_bg, guild_id, &mgr_bg, &sess_bg, &vol_bg, false)
                .await;
        });

        let msg = if collection.is_single_track {
            format!("▸ Em thêm **{first_title}** từ Spotify vào vị trí **#{queue_pos_after}** rồi nha!")
        } else {
            format!(
                "» Em vừa xếp **{count}** bài từ Spotify **{}** vào hàng đợi cho anh rồi đó!",
                collection.name
            )
        };
        reply_ephemeral(ctx, msg).await?;
        return Ok(());
    }

    // 2. Xử lý Playlist YouTube/Mix hoặc SoundCloud Set
    if is_playlist_url(&query) {
        let is_sc = is_soundcloud_url(&query);
        match extract_playlist_entries(&query).await {
            Ok(entries) => {
                let count = entries.len();
                let source_label = if is_sc {
                    Some("SoundCloud Set".to_string())
                } else {
                    Some("YouTube Playlist / Mix".to_string())
                };
                let source_icon = if is_sc {
                    Some(ICON_SOUNDCLOUD.to_string())
                } else {
                    Some(ICON_YOUTUBE.to_string())
                };
                let accent_color = if is_sc { 0xFF5500 } else { 0xFF0033 };

                {
                    let mut call = call_lock.lock().await;
                    for entry in entries {
                        let input: Input = if is_sc {
                            FfmpegYtdlSource::new(entry.url.clone()).into()
                        } else {
                            YoutubeDl::new(http_client.clone(), entry.url.clone()).into()
                        };
                        let meta = TrackMeta {
                            title: entry.title,
                            artist: None,
                            source_url: entry.url,
                            thumbnail: None,
                            duration: entry.duration,
                            start_offset: Duration::ZERO,
                            is_live: false,
                            retried_with_ffmpeg: false,
                            requester: requester.clone(),
                            source_label: source_label.clone(),
                            source_icon: source_icon.clone(),
                            accent_color,
                        };
                        let preload = meta
                            .duration
                            .map(|d| d.saturating_sub(Duration::from_secs(10)));
                        let track = Track::new_with_data(input, Arc::new(meta)).volume(vol);
                        call.enqueue_with_preload(track, preload);
                    }
                }

                let http_bg = Arc::clone(&ctx.serenity_context().http);
                let mgr_bg = Arc::clone(&manager);
                let sess_bg = ctx.data().sessions.clone();
                let vol_bg = ctx.data().guild_volumes.clone();
                tokio::spawn(async move {
                    panel::sync_panel_and_status(
                        &http_bg, guild_id, &mgr_bg, &sess_bg, &vol_bg, false,
                    )
                    .await;
                });

                reply_ephemeral(
                    ctx,
                    format!(
                        "» Em vừa xếp **{count}** bài từ {} vào hàng đợi cho anh nghe dần rồi nha!",
                        if is_sc { "SoundCloud Set" } else { "Playlist / Mix" }
                    ),
                )
                .await?;
                return Ok(());
            }
            Err(err) => {
                if is_sc || (!query.contains("v=") && !query.contains("youtu.be/")) {
                    reply_ephemeral(ctx, err).await?;
                    return Ok(());
                }
                warn!(
                    "Không trích xuất được playlist từ '{}': {}. Chuyển sang phát bài đơn lẻ.",
                    query, err
                );
            }
        }
    }

    // 3. Xử lý 1 link trực tiếp (YouTube / SoundCloud) hoặc từ khóa tìm kiếm (Tối ưu tốc độ phản hồi < 1s)
    let trimmed = query.trim();
    let is_url = trimmed.starts_with("http://") || trimmed.starts_with("https://");
    let is_soundcloud_link = is_soundcloud_url(trimmed);

    let (effective_source, clean_query) = if !is_url {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("sc:") {
            (SearchSource::SoundCloud, trimmed[3..].trim())
        } else if lower.starts_with("soundcloud:") {
            (SearchSource::SoundCloud, trimmed[11..].trim())
        } else {
            (source.unwrap_or(SearchSource::YouTubeMusic), trimmed)
        }
    } else {
        (SearchSource::YouTubeMusic, trimmed)
    };

    let (input, track_meta): (Input, TrackMeta) = if is_url {
        if is_soundcloud_link {
            let mut src = FfmpegYtdlSource::new(clean_query.to_string());
            let aux = src.aux_metadata().await.ok();
            let meta = TrackMeta::from_aux(
                aux,
                clean_query,
                requester.clone(),
                Some("SoundCloud".to_string()),
                Some(ICON_SOUNDCLOUD.to_string()),
                0xFF5500,
            );
            (src.into(), meta)
        } else if is_youtube_url(clean_query) {
            // Lấy metadata cực nhanh (kèm thời lượng thật) qua YouTube InnerTube Player API
            let src = YoutubeDl::new(http_client.clone(), clean_query.to_string());
            let meta = if let Some(fast) = fetch_youtube_fast_meta(&http_client, clean_query).await
            {
                TrackMeta {
                    title: fast.title,
                    artist: fast.artist,
                    source_url: clean_query.to_string(),
                    thumbnail: fast.thumbnail,
                    duration: fast.duration,
                    start_offset: Duration::ZERO,
                    is_live: fast.is_live,
                    retried_with_ffmpeg: false,
                    requester: requester.clone(),
                    source_label: Some("YouTube".to_string()),
                    source_icon: Some(ICON_YOUTUBE.to_string()),
                    accent_color: 0xFF0033,
                }
            } else {
                TrackMeta::from_aux(
                    None,
                    clean_query,
                    requester.clone(),
                    Some("YouTube".to_string()),
                    Some(ICON_YOUTUBE.to_string()),
                    0xFF0033,
                )
            };
            (src.into(), meta)
        } else {
            let mut src = YoutubeDl::new(http_client, clean_query.to_string());
            let aux = src.aux_metadata().await.ok();
            let meta = TrackMeta::from_aux(
                aux,
                clean_query,
                requester.clone(),
                Some("Audio Stream".to_string()),
                Some(ICON_AUDIO_WAVE.to_string()),
                0x5865F2,
            );
            (src.into(), meta)
        }
    } else {
        match effective_source {
            SearchSource::SoundCloud => {
                info!("Tìm kiếm trên SoundCloud cho '{}'", clean_query);
                let mut src = FfmpegYtdlSource::new(format!("scsearch1:{clean_query}"));
                let aux = src.aux_metadata().await.ok();
                let meta = TrackMeta::from_aux(
                    aux,
                    clean_query,
                    requester.clone(),
                    Some("SoundCloud".to_string()),
                    Some(ICON_SOUNDCLOUD.to_string()),
                    0xFF5500,
                );
                (src.into(), meta)
            }
            SearchSource::YouTube => {
                let mut src = YoutubeDl::new_search(http_client, clean_query.to_string());
                let aux = src.aux_metadata().await.ok();
                let meta = TrackMeta::from_aux(
                    aux,
                    clean_query,
                    requester.clone(),
                    Some("YouTube".to_string()),
                    Some(ICON_YOUTUBE.to_string()),
                    0xFF0033,
                );
                (src.into(), meta)
            }
            SearchSource::YouTubeMusic => {
                if let Some(ytm) = search_youtube_music_song(&http_client, clean_query).await {
                    info!(
                        "Tìm thấy bản đĩa nhạc YouTube Music cho '{}': {}",
                        clean_query, ytm.url
                    );
                    // Dùng thẳng metadata từ YouTube Music JSON -> bỏ qua hoàn toàn lần gọi yt-dlp dư thừa!
                    let src = YoutubeDl::new(http_client, ytm.url.clone());
                    let meta = TrackMeta {
                        title: if ytm.title.is_empty() {
                            clean_query.to_string()
                        } else {
                            ytm.title
                        },
                        artist: ytm.artist,
                        source_url: ytm.url,
                        thumbnail: ytm.thumbnail,
                        duration: ytm.duration,
                        start_offset: Duration::ZERO,
                        is_live: false,
                        retried_with_ffmpeg: false,
                        requester: requester.clone(),
                        source_label: Some("Bản đĩa nhạc  •  YouTube Music".to_string()),
                        source_icon: Some(ICON_YT_MUSIC.to_string()),
                        accent_color: 0x1DB954,
                    };
                    (src.into(), meta)
                } else {
                    info!(
                        "Không thấy bản đĩa nhạc cho '{}', chuyển sang tìm kiếm YouTube thường.",
                        clean_query
                    );
                    let mut src = YoutubeDl::new_search(http_client, clean_query.to_string());
                    let aux = src.aux_metadata().await.ok();
                    let meta = TrackMeta::from_aux(
                        aux,
                        clean_query,
                        requester.clone(),
                        Some("YouTube".to_string()),
                        Some(ICON_YOUTUBE.to_string()),
                        0xFF0033,
                    );
                    (src.into(), meta)
                }
            }
        }
    };

    let queue_position = {
        let mut call = call_lock.lock().await;
        let preload = track_meta
            .duration
            .map(|d| d.saturating_sub(Duration::from_secs(10)));
        let track = Track::new_with_data(input, Arc::new(track_meta.clone())).volume(vol);
        call.enqueue_with_preload(track, preload);
        call.queue().len()
    };

    info!(
        "Đã thêm bài '{}' vào guild {} (vị trí #{})",
        track_meta.title, guild_id, queue_position
    );

    // Cập nhật Panel bất đồng bộ để phản hồi /play ngay lập tức (< 1s)
    if queue_position > 1 {
        let http_bg = Arc::clone(&ctx.serenity_context().http);
        let mgr_bg = Arc::clone(&manager);
        let sess_bg = ctx.data().sessions.clone();
        let vol_bg = ctx.data().guild_volumes.clone();
        tokio::spawn(async move {
            panel::sync_panel_and_status(&http_bg, guild_id, &mgr_bg, &sess_bg, &vol_bg, false)
                .await;
        });
    }

    let confirm = if queue_position == 1 {
        format!("▸ Em bật bài **{}** cho anh rồi đó, đeo tai nghe lên thư giãn đi nha!", track_meta.title)
    } else {
        format!(
            "» Em xếp **{}** vào hàng đợi ở vị trí **#{queue_position}** rồi nhé, xong bài này em mở liền!",
            track_meta.title
        )
    };
    reply_ephemeral(ctx, confirm).await?;
    Ok(())
}

/// Bật hoặc tắt lời bài hát thời gian thực ngay trên Panel phát nhạc.
#[poise::command(slash_command, guild_only)]
pub async fn lyrics(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    if manager.get(guild_id).is_none() {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    }

    let enabled = ctx.data().sessions.toggle_lyrics(guild_id).await;
    if enabled {
        panel::spawn_lyric_sync_if_enabled(
            Arc::clone(&ctx.serenity_context().http),
            ctx.data().http_client.clone(),
            guild_id,
            Arc::clone(&manager),
            ctx.data().sessions.clone(),
            ctx.data().guild_volumes.clone(),
        )
        .await;
    } else {
        ctx.data().sessions.stop_lyric_task(guild_id).await;
    }

    panel::sync_panel_and_status(
        &ctx.serenity_context().http,
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
        false,
    )
    .await;

    reply_ephemeral(
        ctx,
        if enabled {
            "✦ Em **BẬT** lời bài hát thời gian thực ngay trên Panel rồi nè, hát theo cùng em đi!"
        } else {
            "✦ Em **TẮT** lời bài hát cho gọn Panel rồi nha."
        },
    )
    .await?;
    Ok(())
}

/// Bật hoặc tắt SponsorBlock (tự động tua qua đoạn không phải nhạc trên MV YouTube).
#[poise::command(slash_command, guild_only)]
pub async fn sponsorblock(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    if manager.get(guild_id).is_none() {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    }

    let enabled = ctx.data().sessions.toggle_sponsorblock(guild_id).await;
    if enabled {
        sb::spawn_watcher_if_enabled(
            ctx.data().http_client.clone(),
            guild_id,
            Arc::clone(&manager),
            ctx.data().sessions.clone(),
        )
        .await;
    } else {
        ctx.data().sessions.stop_sponsorblock_task(guild_id).await;
    }

    reply_ephemeral(
        ctx,
        if enabled {
            "◈ Em **BẬT** SponsorBlock rồi nha — mấy đoạn intro/thoại dài dòng trên MV để em tự tua giúp anh!"
        } else {
            "◈ Em **TẮT** SponsorBlock rồi nhé, anh muốn nghe trọn vẹn cả MV cũng chiều luôn!"
        },
    )
    .await?;
    Ok(())
}

/// Bật hoặc tắt Autoplay (tự động phát bài liên quan dựa trên vài bài vừa nghe khi hết hàng đợi).
#[poise::command(slash_command, guild_only)]
pub async fn autoplay(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    if manager.get(guild_id).is_none() {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    }

    let enabled = ctx.data().sessions.toggle_autoplay(guild_id).await;
    panel::sync_panel_and_status(
        &ctx.serenity_context().http,
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
        false,
    )
    .await;

    reply_ephemeral(
        ctx,
        if enabled {
            "∞ Em **BẬT** Autoplay rồi nhé — hết hàng đợi em tự chọn bài hợp gu bật tiếp cho anh nghe!"
        } else {
            "∞ Em **TẮT** Autoplay rồi nha."
        },
    )
    .await?;
    Ok(())
}

/// Chỉnh thời lượng Crossfade chuyển bài mượt (0 giây = tắt, tối đa 12 giây, mặc định 5 giây).
#[poise::command(slash_command, guild_only)]
pub async fn crossfade(
    ctx: Context<'_>,
    #[description = "Số giây trộn âm thanh chuyển bài (0 = tắt, 1-12 giây, mặc định 5)"]
    #[min = 0]
    #[max = 12]
    seconds: u64,
) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    if manager.get(guild_id).is_none() {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    }

    let applied = ctx.data().sessions.set_crossfade_secs(guild_id, seconds).await;
    if applied > 0 {
        cf::spawn_watcher_if_enabled(
            Arc::clone(&ctx.serenity_context().http),
            ctx.data().http_client.clone(),
            guild_id,
            Arc::clone(&manager),
            ctx.data().sessions.clone(),
            ctx.data().guild_volumes.clone(),
        )
        .await;
        reply_ephemeral(
            ctx,
            format!("≈ Em chỉnh **Crossfade {applied} giây** rồi nhé — chuyển bài êm ru không gợn một chút nào luôn!"),
        )
        .await?;
    } else {
        ctx.data().sessions.stop_crossfade_task(guild_id).await;
        reply_ephemeral(ctx, "≈ Em **TẮT** Crossfade rồi nha.").await?;
    }
    Ok(())
}

/// Quay lại phát bài hát vừa nghe trước đó.
#[poise::command(slash_command, guild_only)]
pub async fn previous(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let msg = match play_previous_track(guild_id, &call_lock, ctx.data()).await {
        Ok(m) | Err(m) => m,
    };
    reply_ephemeral(ctx, msg).await?;
    Ok(())
}

/// Bỏ qua bài hát hiện tại.
#[poise::command(slash_command, guild_only)]
pub async fn skip(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let call = call_lock.lock().await;
    if call.queue().is_empty() {
        reply_ephemeral(ctx, "Hết bài để bỏ qua mất rồi anh ơi.").await?;
        return Ok(());
    }

    let skipped_title = call
        .queue()
        .current()
        .map(|t| t.data::<TrackMeta>().title.clone())
        .unwrap_or_else(|| "Bài hát hiện tại".to_string());

    if let Err(err) = call.queue().skip() {
        reply_ephemeral(ctx, format!("Ủa em không bỏ qua được: {err}")).await?;
    } else {
        reply_ephemeral(ctx, format!("» Em cho qua bài **{skipped_title}** rồi nha, sang bài mới thôi!")).await?;
    }

    Ok(())
}

/// Dừng phát nhạc, xóa toàn bộ hàng đợi, xóa trạng thái kênh và rời kênh voice.
#[poise::command(slash_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    ctx.data().idle_timers.cancel(guild_id).await;

    if let Some(call_lock) = manager.get(guild_id) {
        let mut call = call_lock.lock().await;
        call.queue().stop();
        call.stop();
    }

    panel::close_session_panel(
        &ctx.serenity_context().http,
        guild_id,
        &ctx.data().sessions,
        "Em đã dừng nhạc, dọn sạch hàng đợi và rời kênh voice rồi nhé. Lúc nào muốn nghe lại cứ gọi em!",
    )
    .await;

    if manager.get(guild_id).is_some() {
        if let Err(err) = manager.leave(guild_id).await {
            reply_ephemeral(ctx, format!("Ủa em bị vướng lúc rời kênh: {err}")).await?;
            return Ok(());
        }
        reply_ephemeral(ctx, "■ Em dừng nhạc, dọn hàng đợi rồi rời kênh đây ạ. Gặp lại anh sau nha!").await?;
    } else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
    }

    Ok(())
}

/// Tạm dừng bài hát đang phát.
#[poise::command(slash_command, guild_only)]
pub async fn pause(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let result = {
        let call = call_lock.lock().await;
        call.queue().pause()
    };

    match result {
        Ok(()) => {
            panel::sync_panel_and_status(
                &ctx.serenity_context().http,
                guild_id,
                &manager,
                &ctx.data().sessions,
                &ctx.data().guild_volumes,
                true,
            )
            .await;
            reply_ephemeral(ctx, "❙❙ Em tạm dừng nhạc lại cho anh nghỉ xíu rồi nha.").await?;
        }
        Err(err) => {
            reply_ephemeral(ctx, format!("Ủa em không tạm dừng được: {err}")).await?;
        }
    }

    Ok(())
}

/// Tiếp tục phát bài hát đang bị tạm dừng.
#[poise::command(slash_command, guild_only)]
pub async fn resume(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let result = {
        let call = call_lock.lock().await;
        call.queue().resume()
    };

    match result {
        Ok(()) => {
            panel::sync_panel_and_status(
                &ctx.serenity_context().http,
                guild_id,
                &manager,
                &ctx.data().sessions,
                &ctx.data().guild_volumes,
                true,
            )
            .await;
            reply_ephemeral(ctx, "▸ Em cho nhạc chạy tiếp rồi nè, nghe tiếp thôi anh!").await?;
        }
        Err(err) => {
            reply_ephemeral(ctx, format!("Ủa em không bấm tiếp tục được: {err}")).await?;
        }
    }

    Ok(())
}

/// Bật hoặc tắt chế độ lặp lại bài hát hiện tại.
#[poise::command(slash_command, guild_only, rename = "loop")]
pub async fn loop_track(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let current_url = {
        let call = call_lock.lock().await;
        call.queue()
            .current()
            .map(|t| t.data::<TrackMeta>().source_url.clone())
    };

    let Some(url) = current_url else {
        reply_ephemeral(ctx, "Hiện chưa có bài nào đang phát đâu anh ơi.").await?;
        return Ok(());
    };

    let enabled = ctx.data().sessions.toggle_loop(guild_id).await;
    let msg = if enabled {
        spawn_loop_cache_prefetch(
            ctx.data().http_client.clone(),
            guild_id,
            url,
            ctx.data().sessions.clone(),
        );
        cf::spawn_watcher_if_enabled(
            Arc::clone(&ctx.serenity_context().http),
            ctx.data().http_client.clone(),
            guild_id,
            Arc::clone(&manager),
            ctx.data().sessions.clone(),
            ctx.data().guild_volumes.clone(),
        )
        .await;
        "↻ Em **BẬT** lặp vô hạn bài này rồi nhé — nghiện bài này lắm phải không?"
    } else {
        "↻ Em **TẮT** lặp bài rồi nha, nghe xong sẽ sang bài kế tiếp."
    };

    panel::sync_panel_and_status(
        &ctx.serenity_context().http,
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
        false,
    )
    .await;

    reply_ephemeral(ctx, msg).await?;
    Ok(())
}

/// Xáo trộn ngẫu nhiên các bài hát đang chờ trong hàng đợi.
#[poise::command(slash_command, guild_only)]
pub async fn shuffle(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let total = {
        let call = call_lock.lock().await;
        let total = call.queue().len();
        if total <= 2 {
            reply_ephemeral(ctx, "Cần ít nhất 2 bài đang chờ thì em mới xáo trộn cho anh được nha!").await?;
            return Ok(());
        }
        call.queue().modify_queue(|q| {
            let slice = q.make_contiguous();
            let mut rng = rand::thread_rng();
            slice[1..].shuffle(&mut rng);
        });
        total
    };

    panel::sync_panel_and_status(
        &ctx.serenity_context().http,
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
        false,
    )
    .await;

    reply_ephemeral(ctx, format!("⇄ Em vừa xáo trộn **{}** bài sắp phát rồi đó, nghe cho bất ngờ nha!", total - 1)).await?;
    Ok(())
}

/// Điều chỉnh âm lượng phát nhạc (0% - 200%).
#[poise::command(slash_command, guild_only)]
pub async fn volume(
    ctx: Context<'_>,
    #[description = "Mức âm lượng từ 0 đến 200 (mặc định 100)"]
    #[min = 0]
    #[max = 200]
    percent: u32,
) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let vol = (percent as f32) / 100.0;
    ctx.data().guild_volumes.set(guild_id, vol).await;

    let manager = songbird::get(ctx.serenity_context()).await.unwrap();
    if let Some(call_lock) = manager.get(guild_id) {
        let call = call_lock.lock().await;
        if let Some(current) = call.queue().current() {
            let _ = current.set_volume(vol);
        }
    }

    panel::sync_panel_and_status(
        &ctx.serenity_context().http,
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
        false,
    )
    .await;

    reply_ephemeral(ctx, format!("◈ Em chỉnh âm lượng về **{percent}%** cho vừa tai anh rồi nhé!")).await?;
    Ok(())
}

/// Hiển thị danh sách bài hát đang phát và sắp phát trong hàng đợi (chỉ mình bạn thấy).
#[poise::command(slash_command, guild_only)]
pub async fn queue(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(call_lock) = manager.get(guild_id) else {
        reply_ephemeral(ctx, "Em hiện chưa ở trong kênh voice nào cả anh ơi.").await?;
        return Ok(());
    };

    let tracks = {
        let call = call_lock.lock().await;
        call.queue().current_queue()
    };

    if tracks.is_empty() {
        reply_ephemeral(ctx, "Hàng đợi đang trống trơn nè anh, thả vài bài vào nghe chung đi!").await?;
        return Ok(());
    }

    ctx.send(
        poise::CreateReply::default()
            .embed(build_queue_embed(&tracks))
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// Xem nhanh thông tin bài hát đang phát (chỉ mình bạn thấy).
#[poise::command(slash_command, guild_only)]
pub async fn nowplaying(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().unwrap();
    let manager = songbird::get(ctx.serenity_context()).await.unwrap();

    let Some(built) = panel::build_live_panel_embed(
        guild_id,
        &manager,
        &ctx.data().sessions,
        &ctx.data().guild_volumes,
    )
    .await
    else {
        reply_ephemeral(ctx, "Hiện chưa có bài nào đang phát đâu anh ơi.").await?;
        return Ok(());
    };

    ctx.send(
        poise::CreateReply::default()
            .embed(built.embed)
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

/// Khởi động lại bot (chỉ dành cho chủ bot).
#[poise::command(slash_command)]
pub async fn restart(ctx: Context<'_>) -> Result<(), Error> {
    if ctx.data().owner_id != Some(ctx.author().id) {
        reply_ephemeral(ctx, "Lệnh này chỉ có chủ bot mới dùng được thôi nha!").await?;
        return Ok(());
    }

    reply_ephemeral(ctx, "↻ Em khởi động lại ngay đây, chờ em vài giây nha!").await?;

    if let Some(guild_id) = ctx.guild_id() {
        if let Some(manager) = songbird::get(ctx.serenity_context()).await {
            if let Some(call_lock) = manager.get(guild_id) {
                let mut call = call_lock.lock().await;
                call.queue().stop();
                call.stop();
            }
            let _ = manager.leave(guild_id).await;
        }
        panel::close_session_panel(
            &ctx.serenity_context().http,
            guild_id,
            &ctx.data().sessions,
            "Em đang khởi động lại một xíu cho mượt, chờ em vài giây nhé!",
        )
        .await;
    }

    info!(
        "🔄 Chủ bot ({}) đã gọi /restart. Đang thoát với mã 42 để khởi động lại...",
        ctx.author().id.get()
    );
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        std::process::exit(42);
    });

    Ok(())
}
