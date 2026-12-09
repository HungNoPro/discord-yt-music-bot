use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use rand::Rng;
use songbird::input::{Input, YoutubeDl};
use songbird::tracks::Track;
use songbird::Songbird;
use tracing::{debug, info};

use crate::commands::music::search_youtube_music_song;
use crate::sponsorblock::extract_youtube_video_id;
use crate::state::{
    GuildSessionRegistry, GuildVolumeRegistry, RecentTrack, TrackMeta, ICON_YT_MUSIC,
};

#[derive(Debug, Clone)]
pub struct AutoplayCandidate {
    pub video_id: String,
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

/// Đệ quy gom toàn bộ `playlistPanelVideoRenderer` từ YouTube Music Radio (`RDAMVM<id>`).
fn collect_radio_candidates(val: &serde_json::Value, out: &mut Vec<AutoplayCandidate>) {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(item) = map.get("playlistPanelVideoRenderer") {
                if let Some(vid) = item
                    .pointer("/navigationEndpoint/watchEndpoint/videoId")
                    .and_then(|v| v.as_str())
                {
                    if vid.len() == 11 {
                        let title = item
                            .pointer("/title/runs/0/text")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string();
                        if !title.is_empty() {
                            let artist = item
                                .pointer("/longBylineText/runs/0/text")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned);
                            let duration = item
                                .pointer("/lengthText/runs/0/text")
                                .and_then(|v| v.as_str())
                                .and_then(parse_clock_duration);
                            let thumbnail = item
                                .pointer("/thumbnail/thumbnails")
                                .and_then(|v| v.as_array())
                                .and_then(|arr| arr.last())
                                .and_then(|t| t.get("url"))
                                .and_then(|v| v.as_str())
                                .map(ToOwned::to_owned);

                            out.push(AutoplayCandidate {
                                video_id: vid.to_string(),
                                url: format!("https://www.youtube.com/watch?v={vid}"),
                                title,
                                artist,
                                duration,
                                thumbnail,
                            });
                        }
                    }
                }
            }
            for child in map.values() {
                collect_radio_candidates(child, out);
            }
        }
        serde_json::Value::Array(arr) => {
            for child in arr {
                collect_radio_candidates(child, out);
            }
        }
        _ => {}
    }
}

/// Lấy danh sách bài liên quan từ YouTube Music Radio API (`POST /youtubei/v1/next` với `RDAMVM<video_id>`).
async fn fetch_ytm_radio(
    http_client: &reqwest::Client,
    seed_video_id: &str,
) -> Vec<AutoplayCandidate> {
    let payload = serde_json::json!({
        "videoId": seed_video_id,
        "playlistId": format!("RDAMVM{seed_video_id}"),
        "context": {
            "client": {
                "clientName": "WEB_REMIX",
                "clientVersion": "1.20260101.01.00",
                "hl": "vi",
                "gl": "VN"
            }
        }
    });

    let resp = match http_client
        .post("https://music.youtube.com/youtubei/v1/next?prettyPrint=false")
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Origin", "https://music.youtube.com")
        .header("Referer", "https://music.youtube.com/")
        .timeout(Duration::from_secs(5))
        .body(payload.to_string())
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return Vec::new(),
    };

    let Ok(body) = resp.text().await else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_radio_candidates(&json, &mut out);
    out
}

/// Chọn 1 bài hát liên quan mới dựa trên tối đa 3 bài vừa nghe gần nhất (ưu tiên giao thoa giữa các bài gần đây, loại bỏ bài đã nghe).
pub async fn pick_next_related_track(
    http_client: &reqwest::Client,
    recent_history: &VecDeque<RecentTrack>,
) -> Option<AutoplayCandidate> {
    if recent_history.is_empty() {
        return None;
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_titles: HashSet<String> = HashSet::new();
    for item in recent_history {
        if let Some(id) = &item.video_id {
            seen_ids.insert(id.clone());
        }
        seen_titles.insert(item.title.trim().to_ascii_lowercase());
    }

    // Lấy tối đa 2 bài gần nhất làm hạt giống Radio (nếu bài không phải YouTube thì tìm tương đương trên YouTube Music)
    let mut seed_ids: Vec<String> = Vec::new();
    for item in recent_history.iter().take(3) {
        if seed_ids.len() >= 2 {
            break;
        }
        if let Some(id) = &item.video_id {
            if !seed_ids.contains(id) {
                seed_ids.push(id.clone());
            }
        } else {
            let query = match &item.artist {
                Some(a) if !a.is_empty() => format!("{} {}", item.title, a),
                _ => item.title.clone(),
            };
            if let Some(found) = search_youtube_music_song(http_client, &query).await {
                if let Some(id) = extract_youtube_video_id(&found.url) {
                    if !seed_ids.contains(&id) {
                        seed_ids.push(id);
                    }
                }
            }
        }
    }

    if seed_ids.is_empty() {
        return None;
    }

    // Chấm điểm ứng viên: bài xuất hiện ở cả 2 seed gần nhất hoặc xếp hạng đầu sẽ có điểm cao hơn
    let mut scored: HashMap<String, (i32, AutoplayCandidate)> = HashMap::new();
    for (seed_idx, seed_id) in seed_ids.iter().enumerate() {
        let candidates = fetch_ytm_radio(http_client, seed_id).await;
        let seed_weight: i32 = if seed_idx == 0 { 30 } else { 20 };

        for (rank, cand) in candidates.into_iter().enumerate() {
            if seen_ids.contains(&cand.video_id) {
                continue;
            }
            if seen_titles.contains(&cand.title.trim().to_ascii_lowercase()) {
                continue;
            }
            // Bỏ qua các video quá dài (> 12 phút, thường là compilation / livestream)
            if let Some(dur) = cand.duration {
                if dur.as_secs() > 720 || dur.as_secs() < 45 {
                    continue;
                }
            }

            let rank_bonus = (25_i32 - (rank as i32)).max(1);
            let score = seed_weight + rank_bonus;
            scored
                .entry(cand.video_id.clone())
                .and_modify(|(s, _)| *s += score + 25)
                .or_insert((score, cand));
        }
    }

    let mut ranked: Vec<(i32, AutoplayCandidate)> = scored.into_values().collect();
    if ranked.is_empty() {
        return None;
    }

    ranked.sort_by(|a, b| b.0.cmp(&a.0));

    // Chọn ngẫu nhiên trong top 5 ứng viên phù hợp nhất để cảm giác tự nhiên, không bị nhàm
    let top_n = ranked.len().min(5);
    let pick_idx = rand::thread_rng().gen_range(0..top_n);
    let chosen = ranked.swap_remove(pick_idx).1;
    debug!(
        "Autoplay chọn bài liên quan: '{}' ({}) từ {} seed",
        chosen.title,
        chosen.video_id,
        seed_ids.len()
    );
    Some(chosen)
}

/// Tự động tìm và thêm 1 bài hát liên quan vào hàng đợi nếu Autoplay đang bật.
/// Trả về `true` nếu đã thêm thành công.
pub async fn enqueue_next_autoplay_track(
    http_client: &reqwest::Client,
    guild_id: serenity::GuildId,
    manager: &Arc<Songbird>,
    sessions: &GuildSessionRegistry,
    guild_volumes: &GuildVolumeRegistry,
) -> bool {
    let Some(session) = sessions.get(guild_id).await else {
        return false;
    };
    if !session.autoplay_enabled || session.recent_history.is_empty() {
        return false;
    }

    let Some(candidate) = pick_next_related_track(http_client, &session.recent_history).await
    else {
        return false;
    };

    let Some(call_lock) = manager.get(guild_id) else {
        return false;
    };

    let vol = guild_volumes.get(guild_id).await;
    let input: Input = YoutubeDl::new(http_client.clone(), candidate.url.clone()).into();
    let meta = TrackMeta {
        title: candidate.title.clone(),
        artist: candidate.artist.clone(),
        source_url: candidate.url.clone(),
        thumbnail: candidate.thumbnail.clone(),
        duration: candidate.duration,
        start_offset: Duration::ZERO,
        is_live: false,
        retried_with_ffmpeg: false,
        requester: "Autoplay".to_string(),
        source_label: Some("Autoplay  •  YouTube Music".to_string()),
        source_icon: Some(ICON_YT_MUSIC.to_string()),
        accent_color: 0x1DB954,
    };

    let preload = candidate
        .duration
        .map(|d| d.saturating_sub(Duration::from_secs(10)));
    let track = Track::new_with_data(input, Arc::new(meta)).volume(vol);
    {
        let mut call = call_lock.lock().await;
        call.enqueue_with_preload(track, preload);
    }

    info!(
        "Autoplay đã tự động thêm bài '{}' vào guild {}",
        candidate.title, guild_id
    );
    true
}
