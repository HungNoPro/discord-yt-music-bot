use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::tracks::{LoopState, PlayMode};
use songbird::Songbird;
use tracing::info;

use crate::autoplay;
use crate::panel;
use crate::sponsorblock;
use crate::state::{GuildSessionRegistry, GuildVolumeRegistry, TrackMeta};

/// Khởi chạy tác vụ giám sát Crossfade (trộn âm thanh chuyển bài mượt) cho bài hát đang phát.
/// - Khi bài hiện tại còn `<= crossfade_secs`, bot bắt đầu phát song song bài tiếp theo ở âm lượng `0.0`
///   và thực hiện chuyển âm đường cong cosine (equal-power) trong thời gian thực ngay trong bộ trộn của Songbird.
/// - Nếu Autoplay đang bật và đây là bài cuối hàng đợi, bot tự động nạp sẵn bài liên quan trước 6 giây để Crossfade mượt mà!
pub async fn spawn_watcher_if_enabled(
    http: Arc<serenity::Http>,
    http_client: reqwest::Client,
    guild_id: serenity::GuildId,
    manager: Arc<Songbird>,
    sessions: GuildSessionRegistry,
    guild_volumes: GuildVolumeRegistry,
) {
    sessions.stop_crossfade_task(guild_id).await;

    let Some(session) = sessions.get(guild_id).await else {
        return;
    };
    if session.crossfade_secs == 0 {
        return;
    }

    let Some(call_lock) = manager.get(guild_id) else {
        return;
    };
    let current = {
        let call = call_lock.lock().await;
        call.queue().current()
    };
    if current.is_none() {
        return;
    }

    let task_sessions = sessions.clone();
    let task = tokio::spawn(async move {
        let mut tracked_uuid = None;
        let mut autoplay_prefetched = false;
        let mut prewarmed_next_uuid = None;

        loop {
            let Some(s) = task_sessions.get(guild_id).await else {
                break;
            };
            let fade_secs = s.crossfade_secs;
            if fade_secs == 0 {
                break;
            }

            let Some(cl) = manager.get(guild_id) else {
                break;
            };

            let queue_snapshot = {
                let call = cl.lock().await;
                call.queue().current_queue()
            };

            let Some(current_handle) = queue_snapshot.first().cloned() else {
                break;
            };
            let current_uuid = current_handle.uuid();
            if tracked_uuid != Some(current_uuid) {
                tracked_uuid = Some(current_uuid);
                autoplay_prefetched = false;
                prewarmed_next_uuid = None;
            }

            let meta = current_handle.data::<TrackMeta>().clone();
            let Some(total_dur) = meta.duration else {
                tokio::time::sleep(Duration::from_millis(800)).await;
                continue;
            };

            // Không crossfade những bài quá ngắn
            if total_dur.as_secs() <= fade_secs + 4 {
                tokio::time::sleep(Duration::from_millis(800)).await;
                continue;
            }

            let info = match current_handle.get_info().await {
                Ok(i) => i,
                Err(_) => break,
            };

            if info.playing == PlayMode::End || info.playing == PlayMode::Stop {
                break;
            }

            if info.playing == PlayMode::Play && info.loops != LoopState::Infinite {
                let effective_pos = meta.start_offset + info.position;
                let remaining = total_dur.saturating_sub(effective_pos);

                // 1. Nếu Autoplay đang bật và hàng đợi chỉ còn bài hiện tại -> nạp sẵn bài liên quan trước 22 giây
                if queue_snapshot.len() == 1
                    && s.autoplay_enabled
                    && !autoplay_prefetched
                    && remaining <= Duration::from_secs(fade_secs + 22)
                {
                    autoplay_prefetched = true;
                    let added = autoplay::enqueue_next_autoplay_track(
                        &http_client,
                        guild_id,
                        &manager,
                        &task_sessions,
                        &guild_volumes,
                    )
                    .await;
                    if added {
                        panel::sync_panel_and_status(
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

                // 2. Pre-warm bài kế tiếp trước vùng Crossfade 18 giây (chạy yt-dlp & mở stream ngầm sẵn trong RAM khi bài vẫn đang Pause!)
                if queue_snapshot.len() >= 2 && remaining <= Duration::from_secs(fade_secs + 18) {
                    let next_handle = queue_snapshot[1].clone();
                    let next_uuid = next_handle.uuid();
                    if prewarmed_next_uuid != Some(next_uuid) {
                        prewarmed_next_uuid = Some(next_uuid);
                        let next_title = next_handle.data::<TrackMeta>().title.clone();
                        info!("Pre-warm bài kế tiếp trước Crossfade: '{}'", next_title);
                        tokio::spawn(async move {
                            let _ = next_handle.make_playable_async().await;
                        });
                    }
                }

                // 3. Bắt đầu Crossfade khi còn <= fade_secs và đã có bài tiếp theo
                if queue_snapshot.len() >= 2 && remaining <= Duration::from_secs(fade_secs) {
                    let next_handle = queue_snapshot[1].clone();
                    let next_uuid_str = next_handle.uuid().to_string();
                    let target_vol = guild_volumes.get(guild_id).await;

                    task_sessions
                        .set_fading_track(guild_id, Some(next_uuid_str))
                        .await;
                    let _ = next_handle.set_volume(0.0);
                    let _ = next_handle.play();

                    // Chờ bài mới thực sự bắt đầu xuất mẫu âm thanh (position > 0) trước khi giảm âm bài cũ,
                    // tránh trường hợp bài cũ nhỏ dần về 0 trong khi bài mới vẫn đang đệm mạng!
                    let mut next_ready = false;
                    for _ in 0..40 {
                        if let Ok(ni) = next_handle.get_info().await {
                            if ni.position > Duration::ZERO {
                                next_ready = true;
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }

                    // Tính lại đúng phần thời gian còn lại của bài cũ để trộn trọn vẹn 2 bài chồng lên nhau
                    let actual_remaining = current_handle
                        .get_info()
                        .await
                        .ok()
                        .map(|ci| total_dur.saturating_sub(meta.start_offset + ci.position))
                        .unwrap_or(remaining);
                    let fade_ms = actual_remaining
                        .as_millis()
                        .clamp(1200, (fade_secs as u128) * 1000);
                    let steps = (fade_ms / 100).max(10) as u32;

                    info!(
                        "Crossfade ({}ms, next_ready={}): '{}' -> '{}'",
                        fade_ms,
                        next_ready,
                        meta.title,
                        next_handle.data::<TrackMeta>().title
                    );

                    let mut paused_by_user = false;
                    let mut current_already_ended = false;
                    for step in 1..=steps {
                        tokio::time::sleep(Duration::from_millis(100)).await;

                        let t = (step as f32) / (steps as f32);
                        let in_gain = (t * FRAC_PI_2).sin() * target_vol;
                        let _ = next_handle.set_volume(in_gain.min(target_vol));

                        if !current_already_ended {
                            match current_handle.get_info().await {
                                Ok(cur_info) if cur_info.playing == PlayMode::Play => {
                                    let out_gain = (t * FRAC_PI_2).cos() * target_vol;
                                    let _ = current_handle.set_volume(out_gain.max(0.0));
                                }
                                Ok(cur_info) if cur_info.playing == PlayMode::Pause => {
                                    paused_by_user = true;
                                    let _ = next_handle.pause();
                                    break;
                                }
                                _ => {
                                    // Bài cũ đã kết thúc tự nhiên trong lúc đang fade — tiếp tục fade-in bài mới cho mượt!
                                    current_already_ended = true;
                                }
                            }
                        }
                    }

                    let _ = next_handle.set_volume(target_vol);
                    task_sessions.set_fading_track(guild_id, None).await;

                    if paused_by_user {
                        break;
                    }

                    if !current_already_ended {
                        let _ = current_handle.stop();
                    }

                    // Chờ Songbird đẩy hẳn bài mới (`next_handle`) lên vị trí đầu hàng đợi (tối đa 1.5s)
                    let next_uuid = next_handle.uuid();
                    for _ in 0..15 {
                        let front_is_next = {
                            let call = cl.lock().await;
                            call.queue()
                                .current()
                                .map(|t| t.uuid() == next_uuid)
                                .unwrap_or(false)
                        };
                        if front_is_next {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }

                    task_sessions.set_lyric_state(guild_id, None, None).await;
                    panel::sync_panel_and_status(
                        &http,
                        guild_id,
                        &manager,
                        &task_sessions,
                        &guild_volumes,
                        true,
                    )
                    .await;
                    panel::spawn_lyric_sync_if_enabled(
                        Arc::clone(&http),
                        http_client.clone(),
                        guild_id,
                        Arc::clone(&manager),
                        task_sessions.clone(),
                        guild_volumes.clone(),
                    )
                    .await;
                    sponsorblock::spawn_watcher_if_enabled(
                        http_client.clone(),
                        guild_id,
                        Arc::clone(&manager),
                        task_sessions.clone(),
                    )
                    .await;
                    // Tiếp tục vòng lặp để theo dõi bài kế tiếp (không cần đệ quy)
                    continue;
                }

                // Khi còn xa cuối bài (> fade_secs + 30s), chỉ kiểm tra mỗi 2 giây để tiết kiệm CPU tối đa
                let wait_ms = if remaining > Duration::from_secs(fade_secs + 30) {
                    2000
                } else {
                    400
                };
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }

            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    });

    sessions.set_crossfade_task(guild_id, task.abort_handle()).await;
}
