use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::input::core::io::MediaSource;
use songbird::input::{AudioStream, AudioStreamError, Compose, Input, YoutubeDl};
use tracing::info;

use crate::commands::music::search_youtube_music_song;

#[derive(Debug, Clone)]
pub struct SpotifyTrack {
    pub title: String,
    pub artist: String,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct SpotifyCollection {
    pub name: String,
    pub is_single_track: bool,
    pub thumbnail: Option<String>,
    pub tracks: Vec<SpotifyTrack>,
}

/// Kiểm tra xem URL có phải link Spotify (track / album / playlist) hay không.
pub fn is_spotify_url(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && lower.contains("open.spotify.com/")
}

/// Tách `(kind, id)` từ link Spotify (hỗ trợ cả `/intl-vi/`, `?si=...`).
fn parse_spotify_kind_and_id(url: &str) -> Option<(&'static str, String)> {
    let without_query = url.split('?').next().unwrap_or(url);
    let segments: Vec<&str> = without_query.split('/').filter(|s| !s.is_empty()).collect();

    for (idx, seg) in segments.iter().enumerate() {
        let kind = match *seg {
            "track" => "track",
            "playlist" => "playlist",
            "album" => "album",
            _ => continue,
        };
        if let Some(id) = segments.get(idx + 1) {
            if !id.is_empty() {
                return Some((kind, (*id).to_string()));
            }
        }
    }
    None
}

/// Lấy danh sách bài hát từ trang Spotify Embed (không cần Spotify API key).
pub async fn fetch_spotify_tracks(
    http_client: &reqwest::Client,
    url: &str,
    max_tracks: usize,
) -> Result<SpotifyCollection, String> {
    let (kind, id) = parse_spotify_kind_and_id(url).ok_or_else(|| {
        "Link Spotify không hợp lệ (chỉ hỗ trợ link track, album hoặc playlist).".to_string()
    })?;

    let embed_url = format!("https://open.spotify.com/embed/{kind}/{id}");
    let resp = http_client
        .get(&embed_url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Không thể kết nối tới Spotify: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Spotify trả về mã lỗi {} (playlist/album có thể đang để chế độ riêng tư).",
            resp.status()
        ));
    }

    let html = resp
        .text()
        .await
        .map_err(|e| format!("Không đọc được dữ liệu từ Spotify: {e}"))?;

    let marker = r#"<script id="__NEXT_DATA__" type="application/json">"#;
    let start = html
        .find(marker)
        .ok_or_else(|| "Không tìm thấy dữ liệu bài hát trên trang Spotify này.".to_string())?
        + marker.len();
    let rest = &html[start..];
    let end = rest
        .find("</script>")
        .ok_or_else(|| "Cấu trúc trang Spotify bị gián đoạn.".to_string())?;
    let json_str = &rest[..end];

    let json: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|e| format!("Không phân tích được dữ liệu JSON của Spotify: {e}"))?;

    let entity = json
        .pointer("/props/pageProps/state/data/entity")
        .ok_or_else(|| "Không tìm thấy thông tin playlist/bài hát Spotify.".to_string())?;

    let name = entity
        .get("name")
        .or_else(|| entity.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("Spotify")
        .to_string();

    let thumbnail = entity
        .pointer("/coverArt/sources/0/url")
        .or_else(|| entity.pointer("/visualIdentity/image/0/url"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    let mut tracks = Vec::new();

    if kind == "track" {
        let artist = entity
            .get("artists")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .or_else(|| {
                entity
                    .get("subtitle")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default()
            .replace('\u{a0}', " ");

        let duration = entity
            .get("duration")
            .and_then(|v| v.as_u64())
            .map(Duration::from_millis);

        tracks.push(SpotifyTrack {
            title: name.clone(),
            artist,
            duration,
        });
    } else if let Some(list) = entity.get("trackList").and_then(|v| v.as_array()) {
        for item in list.iter().take(max_tracks) {
            let title = item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let artist = item
                .get("subtitle")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace('\u{a0}', " ")
                .trim()
                .to_string();
            let duration = item
                .get("duration")
                .and_then(|v| v.as_u64())
                .map(Duration::from_millis);

            tracks.push(SpotifyTrack {
                title,
                artist,
                duration,
            });
        }
    }

    if tracks.is_empty() {
        return Err("Danh sách Spotify trống hoặc không đọc được bài hát nào.".to_string());
    }

    Ok(SpotifyCollection {
        name,
        is_single_track: kind == "track",
        thumbnail,
        tracks,
    })
}

/// Nguồn âm thanh lazy cho các bài hát từ Spotify:
/// Chỉ tìm bản đĩa nhạc trên YouTube Music (hoặc fallback YouTube thường) đúng lúc bài hát bắt đầu phát!
pub struct YtmLazySearchSource {
    http_client: reqwest::Client,
    search_query: String,
}

impl YtmLazySearchSource {
    pub fn new(http_client: reqwest::Client, search_query: impl Into<String>) -> Self {
        Self {
            http_client,
            search_query: search_query.into(),
        }
    }
}

#[serenity::async_trait]
impl Compose for YtmLazySearchSource {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let mut inner = if let Some(ytm) =
            search_youtube_music_song(&self.http_client, &self.search_query).await
        {
            info!(
                "Spotify -> YouTube Music bản đĩa nhạc cho '{}': {}",
                self.search_query, ytm.url
            );
            YoutubeDl::new(self.http_client.clone(), ytm.url)
        } else {
            info!(
                "Spotify -> YouTube tìm kiếm thường cho '{}'",
                self.search_query
            );
            YoutubeDl::new_search(self.http_client.clone(), self.search_query.clone())
        };

        inner.create_async().await
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

impl From<YtmLazySearchSource> for Input {
    fn from(val: YtmLazySearchSource) -> Self {
        Input::Lazy(Box::new(val))
    }
}
