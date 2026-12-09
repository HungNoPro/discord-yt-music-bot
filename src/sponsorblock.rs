use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::input::Input;
use songbird::tracks::{PlayMode, Track};
use songbird::Songbird;
use tracing::{info, warn};

use crate::ffmpeg_source::FfmpegYtdlSource;
use crate::state::{GuildSessionRegistry, TrackMeta};

#[derive(Debug, Clone)]
pub struct SkipSegment {
    pub start: Duration,
    pub end: Duration,
    pub category: String,
    pub video_duration: Option<Duration>,
}

/// Trích xuất 11 ký tự YouTube Video ID từ link `youtube.com/watch?v=...`, `music.youtube.com/watch?v=...`, `youtu.be/...`.
pub fn extract_youtube_video_id(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("youtube.com/") && !lower.contains("youtu.be/") {
        return None;
    }

    if let Some(idx) = trimmed.find("v=") {
        let rest = &trimmed[idx + 2..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() == 11 {
            return Some(id);
        }
    }

    if let Some(idx) = lower.find("youtu.be/") {
        let rest = &trimmed[idx + 9..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() == 11 {
            return Some(id);
        }
    }

    for marker in ["/shorts/", "/live/", "/embed/"] {
        if let Some(idx) = lower.find(marker) {
            let rest = &trimmed[idx + marker.len()..];
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() == 11 {
                return Some(id);
            }
        }
    }

    None
}

/// Truy vấn API SponsorBlock (miễn phí, không cần API key) để lấy các đoạn không phải nhạc (`music_offtopic`, `sponsor`, `selfpromo`).
pub async fn fetch_skip_segments(
    http_client: &reqwest::Client,
    video_id: &str,
) -> Vec<SkipSegment> {
    let url = format!(
        "https://sponsor.ajay.app/api/skipSegments?videoID={video_id}&categories=%5B%22music_offtopic%22,%22sponsor%22,%22selfpromo%22%5D"
    );

    let resp = match http_client
        .get(&url)
        .header("User-Agent", "discord-yt-music-bot/0.1 (self-hosted)")
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return Vec::new(),
    };

    let Ok(body) = resp.text().await else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&body) else {
        return Vec::new();
    };

    let mut segments: Vec<SkipSegment> = items
        .iter()
        .filter_map(|item| {
            let seg = item.get("segment")?.as_array()?;
            let start_s = seg.first()?.as_f64()?;
            let end_s = seg.get(1)?.as_f64()?;
            if !start_s.is_finite() || !end_s.is_finite() || end_s <= start_s + 1.0 {
                return None;
            }
            let category = item
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("music_offtopic")
                .to_string();
            let video_duration = item
                .get("videoDuration")
                .and_then(|v| v.as_f64())
                .filter(|&d| d.is_finite() && d > 0.0)
                .map(Duration::from_secs_f64);

            Some(SkipSegment {
                start: Duration::from_secs_f64(start_s.max(0.0)),
                end: Duration::from_secs_f64(end_s),
                category,
                video_duration,
            })
        })
        .collect();

    segments.sort_by_key(|s| s.start);
    segments
}

/// Khởi chạy watcher SponsorBlock cho bài YouTube đang phát (tự động tua qua đoạn intro/outro/thoại không phải nhạc).
pub async fn spawn_watcher_if_enabled(
    http_client: reqwest::Client,
    guild_id: serenity::GuildId,
    manager: Arc<Songbird>,
    sessions: GuildSessionRegistry,
) {
    sessions.stop_sponsorblock_task(guild_id).await;

    let Some(session) = sessions.get(guild_id).await else {
        return;
    };
    if !session.sponsorblock_enabled {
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

    let meta = handle.data::<TrackMeta>().clone();
    let Some(video_id) = extract_youtube_video_id(&meta.source_url) else {
        return;
    };

    let track_uuid = handle.uuid();
    let task_sessions = sessions.clone();

    let task = tokio::spawn(async move {
        let segments = fetch_skip_segments(&http_client, &video_id).await;
        if segments.is_empty() {
            return;
        }

        let seg_summary = segments
            .iter()
            .map(|s| {
                format!(
                    "{:.1}s-{:.1}s({})",
                    s.start.as_secs_f64(),
                    s.end.as_secs_f64(),
                    s.category
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        info!(
            "SponsorBlock: tìm thấy {} đoạn cho {} ({}): [{}]",
            segments.len(),
            video_id,
            meta.title,
            seg_summary
        );

        let mut skipped = vec![false; segments.len()];

        loop {
            let Some(s) = task_sessions.get(guild_id).await else {
                break;
            };
            if !s.sponsorblock_enabled {
                break;
            }

            let Some(cl) = manager.get(guild_id) else {
                break;
            };
            let is_same_track = {
                let call = cl.lock().await;
                call.queue()
                    .current()
                    .map(|t| t.uuid() == track_uuid)
                    .unwrap_or(false)
            };
            if !is_same_track {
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
                let pos = meta.start_offset + info.position;
                for (idx, seg) in segments.iter().enumerate() {
                    if skipped[idx] {
                        continue;
                    }
                    // Nếu vị trí đang nằm trong đoạn không phải nhạc
                    if pos >= seg.start && pos + Duration::from_millis(500) < seg.end {
                        skipped[idx] = true;

                        // Kiểm tra nếu đây là đoạn outro sát cuối bài -> chuyển thẳng sang bài tiếp theo!
                        let total_dur = seg.video_duration.or(meta.duration);
                        let is_outro = total_dur
                            .map(|d| seg.end + Duration::from_secs(3) >= d)
                            .unwrap_or(false);

                        if is_outro {
                            info!(
                                "SponsorBlock: bỏ qua đoạn outro ({:.1}s -> {:.1}s) của '{}', chuyển bài tiếp theo.",
                                seg.start.as_secs_f64(),
                                seg.end.as_secs_f64(),
                                meta.title
                            );
                            let call = cl.lock().await;
                            let _ = call.queue().skip();
                            return;
                        } else {
                            info!(
                                "SponsorBlock: tua qua đoạn {} ({:.1}s -> {:.1}s) của '{}'",
                                seg.category,
                                seg.start.as_secs_f64(),
                                seg.end.as_secs_f64(),
                                meta.title
                            );
                            match handle.seek_async(seg.end).await {
                                Ok(actual) => {
                                    info!(
                                        "SponsorBlock: đã tua thành công tới {:.1}s.",
                                        actual.as_secs_f64()
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        "SponsorBlock: stream gốc không hỗ trợ seek ({:?}) -> tự động nhảy tới {:.1}s bằng ffmpeg -ss!",
                                        err,
                                        seg.end.as_secs_f64()
                                    );
                                    let mut new_meta = (*meta).clone();
                                    new_meta.start_offset = seg.end;
                                    new_meta.retried_with_ffmpeg = true;
                                    let new_input: Input =
                                        FfmpegYtdlSource::new_at(meta.source_url.clone(), seg.end)
                                            .into();
                                    let new_track = Track::new_with_data(new_input, Arc::new(new_meta))
                                        .volume(info.volume);
                                    let mut call = cl.lock().await;
                                    call.enqueue_with_preload(new_track, None);
                                    call.queue().modify_queue(|q| {
                                        if q.len() >= 2 {
                                            if let Some(last) = q.pop_back() {
                                                q.insert(1, last);
                                            }
                                        }
                                    });
                                    let _ = call.queue().skip();
                                    return;
                                }
                            }
                            break;
                        }
                    }
                }

                // Nếu đã xử lý hết toàn bộ đoạn SponsorBlock -> dừng watcher luôn để tiết kiệm CPU
                if skipped.iter().all(|&done| done) {
                    break;
                }

                // Ngủ thông minh: nếu còn cách đoạn cần bỏ qua > 3 giây thì giảm tần suất kiểm tra
                let next_sleep = segments
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !skipped[*i])
                    .filter_map(|(_, seg)| seg.start.checked_sub(pos))
                    .min()
                    .map(|dist| {
                        if dist > Duration::from_secs(4) {
                            1200
                        } else {
                            400
                        }
                    })
                    .unwrap_or(1000);
                tokio::time::sleep(Duration::from_millis(next_sleep)).await;
                continue;
            }

            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    });

    sessions
        .set_sponsorblock_task(guild_id, task.abort_handle())
        .await;
}
