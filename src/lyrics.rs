use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tracing::{debug, info};

#[derive(Debug, Clone)]
pub struct LyricLine {
    pub time: Duration,
    pub text: String,
}

#[derive(Debug, Clone)]
pub enum TrackLyrics {
    Synced(Vec<LyricLine>),
    Plain(Vec<String>),
    NotFound,
}

/// RAM cache (tối đa 100 bài, gồm cả cache âm) để tránh gọi lặp API khi bật/tắt Lyrics hoặc nghe lại.
fn lyrics_cache() -> &'static Mutex<HashMap<String, TrackLyrics>> {
    static CACHE: OnceLock<Mutex<HashMap<String, TrackLyrics>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Dọn sạch các cụm từ nhiễu trong tiêu đề YouTube (`(Official Video)`, `[MV]`, `| ...`, ` - Ca sĩ`).
fn clean_title_for_lyrics(raw: &str) -> String {
    let mut s = raw.trim().to_string();

    // Cắt phần sau dấu `|` nếu tiêu đề kiểu "TÊN BÀI | OFFICIAL MV | CA SĨ"
    if let Some((left, _)) = s.split_once('|') {
        if left.trim().chars().count() >= 2 {
            s = left.trim().to_string();
        }
    }

    // Bỏ nội dung trong ngoặc tròn / ngoặc vuông chứa từ khóa nhiễu
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '(' || c == '[' {
            let close = if c == '(' { ')' } else { ']' };
            let mut inner = String::new();
            for nc in chars.by_ref() {
                if nc == close {
                    break;
                }
                inner.push(nc);
            }
            let lower = inner.to_ascii_lowercase();
            let is_noise = [
                "official",
                "video",
                "audio",
                "lyric",
                "mv",
                "visualizer",
                "remaster",
                "hd",
                "4k",
                "live",
                "remix",
                "lofi",
                "karaoke",
                "beat",
                "feat.",
                "ft.",
                "prod.",
            ]
            .iter()
            .any(|kw| lower.contains(kw));
            if !is_noise && !inner.trim().is_empty() {
                out.push(' ');
                out.push_str(inner.trim());
            }
        } else {
            out.push(c);
        }
    }

    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // Nếu có dạng "Ca Sĩ - Tên Bài" hoặc "Tên Bài - Ca Sĩ", xử lý ở tầng gọi bằng cách giữ bản gọn
    cleaned
}

/// Tách ca sĩ chính từ chuỗi nhiều nghệ sĩ (`A, B`, `A & B`, `A feat. B`, `A x B`, `A / B`).
fn extract_primary_artist(artist: &str) -> String {
    let trimmed = artist.trim();
    let lower = trimmed.to_ascii_lowercase();
    let seps = [" feat. ", " ft. ", " feat ", " ft ", " x ", " × ", ",", "&", "/"];
    let mut cut = trimmed.len();
    for sep in seps {
        if let Some(pos) = lower.find(sep) {
            if pos > 0 && pos < cut {
                cut = pos;
            }
        }
    }
    // Bỏ hậu tố "- Topic" của YouTube Art Track
    let base = trimmed[..cut].trim();
    base.strip_suffix("- Topic")
        .or_else(|| base.strip_suffix("Official"))
        .unwrap_or(base)
        .trim()
        .to_string()
}

/// Nếu tiêu đề có dạng `"Nghệ Sĩ - Tên Bài"` (hay gặp trên MV YouTube), tách ra `(title, artist)` chuẩn hơn.
fn split_title_artist(raw_title: &str, raw_artist: Option<&str>) -> (String, Option<String>) {
    let cleaned = clean_title_for_lyrics(raw_title);
    let artist_opt = raw_artist
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_suffix("- Topic").unwrap_or(s).trim().to_string());

    if let Some((left, right)) = cleaned.split_once(" - ") {
        let l = left.trim();
        let r = right.trim();
        if l.chars().count() >= 2 && r.chars().count() >= 2 {
            // Nếu phần trái khớp tên kênh/ca sĩ -> phần phải là tên bài hát
            if let Some(ref art) = artist_opt {
                let art_low = art.to_lowercase();
                if art_low.contains(&l.to_lowercase()) || l.to_lowercase().contains(&art_low) {
                    return (r.to_string(), Some(l.to_string()));
                }
            }
            // Ngược lại thường là "Tên Bài - Ca Sĩ" trên nhạc Việt
            return (
                l.to_string(),
                artist_opt.or_else(|| Some(r.to_string())),
            );
        }
    }

    (cleaned, artist_opt)
}

/// Mã hóa query string cơ bản cho URL (UTF-8 percent-encoding, dấu cách thành `+`).
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Mã hóa đường dẫn URL (dấu cách thành `%20`, dùng cho `lyrics.ovh`).
fn url_encode_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Giải mã Base64 chuẩn gọn nhẹ không cần crate ngoài (dùng cho Kugou LRC).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;

    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Phân tích timestamp `[mm:ss.xx]` / `[mm:ss.xxx]` / `[mm:ss:xx]` sang mili-giây.
fn parse_lrc_timestamp(ts: &str) -> Option<u64> {
    let (min_str, rest) = ts.split_once(':')?;
    let mins = min_str.trim().parse::<u64>().ok()?;

    let (sec_str, frac_ms) = if let Some((s, frac)) = rest.split_once('.').or_else(|| rest.split_once(':')) {
        let f = frac.trim();
        let ms = match f.len() {
            0 => 0,
            1 => f.parse::<u64>().ok()? * 100,
            2 => f.parse::<u64>().ok()? * 10,
            _ => f[..3].parse::<u64>().ok()?,
        };
        (s, ms)
    } else {
        (rest, 0)
    };

    let secs = sec_str.trim().parse::<u64>().ok()?;
    Some((mins * 60 + secs) * 1000 + frac_ms)
}

/// Phân tích chuỗi LRC chuẩn (hỗ trợ nhiều timestamp trên cùng 1 dòng và thẻ `[offset:+/-ms]`).
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let clean_raw = raw.trim_start_matches('\u{FEFF}');
    let mut lines = Vec::new();
    let mut offset_ms: i64 = 0;

    for raw_line in clean_raw.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }

        // Kiểm tra thẻ [offset:+/-ms]
        if let Some(rest) = trimmed.strip_prefix("[offset:") {
            if let Some(end) = rest.find(']') {
                if let Ok(val) = rest[..end].trim().parse::<i64>() {
                    offset_ms = val;
                }
            }
            continue;
        }

        // Tách tất cả timestamp ở đầu dòng: [00:32.10][01:45.20]Lời bài hát
        let mut cursor = trimmed;
        let mut timestamps = Vec::new();
        while cursor.starts_with('[') {
            let Some(end) = cursor.find(']') else {
                break;
            };
            let inside = &cursor[1..end];
            if let Some(ms) = parse_lrc_timestamp(inside) {
                timestamps.push(ms);
                cursor = &cursor[end + 1..];
            } else {
                // Thẻ metadata ([ti:...], [ar:...], ...) -> bỏ qua cả dòng
                timestamps.clear();
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = cursor.trim();
        if text.is_empty() {
            continue;
        }

        for ms in timestamps {
            let shifted = (ms as i64 - offset_ms).max(0) as u64;
            lines.push(LyricLine {
                time: Duration::from_millis(shifted),
                text: text.to_string(),
            });
        }
    }

    lines.sort_by_key(|l| l.time);

    // Đảm bảo danh sách hợp lệ: có ít nhất 1 dòng mốc thời gian > 0
    if lines.iter().any(|l| !l.time.is_zero()) {
        lines
    } else {
        Vec::new()
    }
}

/// Parse timestamp TTML (`mm:ss.xxx`, `hh:mm:ss.xxx`, hoặc `123.45s`) sang Duration.
fn parse_ttml_time(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    if let Some(sec_part) = s.strip_suffix('s') {
        let secs = sec_part.trim().parse::<f64>().ok()?;
        if secs.is_finite() && secs >= 0.0 {
            return Some(Duration::from_millis((secs * 1000.0).round() as u64));
        }
        return None;
    }

    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [m, sec] => {
            let mins = m.parse::<u64>().ok()?;
            let secs = sec.parse::<f64>().ok()?;
            if secs.is_finite() && secs >= 0.0 {
                let ms = mins * 60_000 + (secs * 1000.0).round() as u64;
                Some(Duration::from_millis(ms))
            } else {
                None
            }
        }
        [h, m, sec] => {
            let hours = h.parse::<u64>().ok()?;
            let mins = m.parse::<u64>().ok()?;
            let secs = sec.parse::<f64>().ok()?;
            if secs.is_finite() && secs >= 0.0 {
                let ms = hours * 3_600_000 + mins * 60_000 + (secs * 1000.0).round() as u64;
                Some(Duration::from_millis(ms))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Trích xuất lời đồng bộ theo dòng từ TTML XML (`<p begin="...">...</p>`).
fn parse_ttml_lines(xml: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    let mut rest = xml;

    while let Some(p_start) = rest.find("<p ") {
        let after_p = &rest[p_start..];
        let Some(tag_end) = after_p.find('>') else {
            break;
        };
        let open_tag = &after_p[..tag_end + 1];
        let after_open = &after_p[tag_end + 1..];
        let Some(p_close) = after_open.find("</p>") else {
            break;
        };
        let inner = &after_open[..p_close];
        rest = &after_open[p_close + 4..];

        // Bỏ qua các thẻ phụ nền / bản dịch / phiên âm
        if open_tag.contains("x-bg")
            || open_tag.contains("x-translation")
            || open_tag.contains("x-roman")
        {
            continue;
        }

        // Tìm thuộc tính begin="..."
        let Some(begin_pos) = open_tag.find("begin=\"") else {
            continue;
        };
        let begin_rest = &open_tag[begin_pos + 7..];
        let Some(begin_end) = begin_rest.find('"') else {
            continue;
        };
        let Some(time) = parse_ttml_time(&begin_rest[..begin_end]) else {
            continue;
        };

        // Xóa tất cả thẻ XML con bên trong <p>...</p>
        let mut plain = String::with_capacity(inner.len());
        let mut in_tag = false;
        for ch in inner.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => plain.push(ch),
                _ => {}
            }
        }
        let text = decode_xml_entities(&plain)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() {
            lines.push(LyricLine { time, text });
        }
    }

    lines.sort_by_key(|l| l.time);
    if lines.iter().any(|l| !l.time.is_zero()) {
        lines
    } else {
        Vec::new()
    }
}

/// Nguồn #1: LRCLIB (`/api/get` chính xác -> fallback `/api/search` lọc lệch thời lượng <= 6s).
async fn fetch_from_lrclib(
    http_client: &reqwest::Client,
    title: &str,
    artist: Option<&str>,
    duration: Option<Duration>,
) -> TrackLyrics {
    let ua = "discord-yt-music-bot/0.2 (self-hosted)";

    // Bước 1: Thử /api/get khi có artist + duration
    if let (Some(art), Some(dur)) = (artist, duration) {
        let get_url = format!(
            "https://lrclib.net/api/get?track_name={}&artist_name={}&duration={}",
            url_encode(title),
            url_encode(art),
            dur.as_secs()
        );
        if let Ok(resp) = http_client
            .get(&get_url)
            .header("User-Agent", ua)
            .timeout(Duration::from_secs(4))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.text().await {
                    if let Ok(item) = serde_json::from_str::<serde_json::Value>(&body) {
                        if let Some(synced) = item.get("syncedLyrics").and_then(|v| v.as_str()) {
                            let parsed = parse_lrc(synced);
                            if !parsed.is_empty() {
                                debug!("LRCLIB (/get) khớp synced ({} dòng)", parsed.len());
                                return TrackLyrics::Synced(parsed);
                            }
                        }
                    }
                }
            }
        }
    }

    // Bước 2: Fallback sang /api/search
    let query = match artist {
        Some(a) if !a.is_empty() && !title.to_lowercase().contains(&a.to_lowercase()) => {
            format!("{title} {a}")
        }
        _ => title.to_string(),
    };
    let search_url = format!("https://lrclib.net/api/search?q={}", url_encode(&query));
    let resp = match http_client
        .get(&search_url)
        .header("User-Agent", ua)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(body) = resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&body) else {
        return TrackLyrics::NotFound;
    };

    let target_secs = duration.map(|d| d.as_secs_f64());

    // Chọn bản syncedLyrics có độ lệch thời lượng nhỏ nhất (ưu tiên <= 6s)
    let mut best_synced: Option<(f64, Vec<LyricLine>)> = None;
    let mut fallback_synced: Option<Vec<LyricLine>> = None;
    let mut best_plain: Option<Vec<String>> = None;

    for item in items.iter().take(12) {
        let item_dur = item.get("duration").and_then(|v| v.as_f64());
        let diff = match (target_secs, item_dur) {
            (Some(t), Some(d)) => (t - d).abs(),
            _ => 0.0,
        };

        if let Some(synced) = item.get("syncedLyrics").and_then(|v| v.as_str()) {
            let parsed = parse_lrc(synced);
            if !parsed.is_empty() {
                if target_secs.is_none() || diff <= 6.0 {
                    if best_synced
                        .as_ref()
                        .map(|(best_d, _)| diff < *best_d)
                        .unwrap_or(true)
                    {
                        best_synced = Some((diff, parsed));
                    }
                } else if fallback_synced.is_none() {
                    fallback_synced = Some(parsed);
                }
            }
        }

        if best_plain.is_none() {
            if let Some(plain) = item.get("plainLyrics").and_then(|v| v.as_str()) {
                let lines: Vec<String> = plain
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                if !lines.is_empty() {
                    best_plain = Some(lines);
                }
            }
        }
    }

    if let Some((_, lines)) = best_synced {
        return TrackLyrics::Synced(lines);
    }
    if let Some(lines) = fallback_synced {
        return TrackLyrics::Synced(lines);
    }
    if let Some(lines) = best_plain {
        return TrackLyrics::Plain(lines);
    }
    TrackLyrics::NotFound
}

/// Nguồn #2: Kugou Lyrics (kho nhạc Việt / Hoa / Hàn / Nhật cực mạnh, trả thẳng LRC Base64).
async fn fetch_from_kugou(
    http_client: &reqwest::Client,
    title: &str,
    primary_artist: Option<&str>,
    duration: Option<Duration>,
) -> TrackLyrics {
    let keyword = match primary_artist {
        Some(a) if !a.is_empty() => format!("{a} - {title}"),
        _ => title.to_string(),
    };
    let dur_ms = duration.map(|d| d.as_millis() as u64).unwrap_or(0);
    let search_url = if dur_ms > 0 {
        format!(
            "https://lyrics.kugou.com/search?ver=1&man=yes&client=pc&keyword={}&duration={}",
            url_encode(&keyword),
            dur_ms
        )
    } else {
        format!(
            "https://lyrics.kugou.com/search?ver=1&man=yes&client=pc&keyword={}",
            url_encode(&keyword)
        )
    };

    let resp = match http_client
        .get(&search_url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(body) = resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return TrackLyrics::NotFound;
    };
    let Some(candidates) = json.get("candidates").and_then(|v| v.as_array()) else {
        return TrackLyrics::NotFound;
    };
    if candidates.is_empty() {
        return TrackLyrics::NotFound;
    }

    // Chọn ứng viên có độ lệch thời lượng nhỏ nhất (<= 4000ms nếu biết duration)
    let mut best: Option<(u64, &str, &str)> = None;
    for cand in candidates.iter().take(10) {
        let Some(id) = cand.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(key) = cand.get("accesskey").and_then(|v| v.as_str()) else {
            continue;
        };
        let cand_ms = cand.get("duration").and_then(|v| v.as_u64()).unwrap_or(0);
        let diff = if dur_ms > 0 && cand_ms > 0 {
            dur_ms.abs_diff(cand_ms)
        } else {
            0
        };
        if dur_ms > 0 && cand_ms > 0 && diff > 4500 {
            continue;
        }
        if best.map(|(best_d, _, _)| diff < best_d).unwrap_or(true) {
            best = Some((diff, id, key));
        }
    }

    let Some((_, id, accesskey)) = best else {
        return TrackLyrics::NotFound;
    };

    let dl_url = format!(
        "https://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8",
        url_encode(id),
        url_encode(accesskey)
    );
    let dl_resp = match http_client
        .get(&dl_url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(dl_body) = dl_resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(dl_json) = serde_json::from_str::<serde_json::Value>(&dl_body) else {
        return TrackLyrics::NotFound;
    };
    let Some(content_b64) = dl_json.get("content").and_then(|v| v.as_str()) else {
        return TrackLyrics::NotFound;
    };
    let Some(bytes) = decode_base64(content_b64) else {
        return TrackLyrics::NotFound;
    };
    let lrc_text = String::from_utf8_lossy(&bytes);
    let parsed = parse_lrc(&lrc_text);
    if !parsed.is_empty() {
        debug!("Kugou khớp synced ({} dòng)", parsed.len());
        TrackLyrics::Synced(parsed)
    } else {
        TrackLyrics::NotFound
    }
}

/// Nguồn #3: LyricsPlus v2 (tổng hợp Apple Music / Musixmatch / Spotify).
async fn fetch_from_lyricsplus(
    http_client: &reqwest::Client,
    title: &str,
    artist: Option<&str>,
    duration: Option<Duration>,
) -> TrackLyrics {
    let mut url = format!(
        "https://lyricsplus.prjktla.my.id/v2/lyrics/get?title={}&source=apple,lyricsplus,musixmatch-word,spotify",
        url_encode(title)
    );
    if let Some(a) = artist.filter(|s| !s.is_empty()) {
        url.push_str(&format!("&artist={}", url_encode(a)));
    }
    if let Some(d) = duration {
        url.push_str(&format!("&duration={}", d.as_secs()));
    }

    let resp = match http_client
        .get(&url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(body) = resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return TrackLyrics::NotFound;
    };
    let Some(items) = json.get("lyrics").and_then(|v| v.as_array()) else {
        return TrackLyrics::NotFound;
    };

    let mut lines = Vec::new();
    for item in items {
        let Some(time_ms) = item.get("time").and_then(|v| v.as_u64()) else {
            continue;
        };
        let mut text = item
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        if text.is_empty() {
            if let Some(syllables) = item.get("syllabus").and_then(|v| v.as_array()) {
                let mut joined = String::new();
                for syl in syllables {
                    if syl
                        .get("isBackground")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    if let Some(t) = syl.get("text").and_then(|v| v.as_str()) {
                        joined.push_str(t);
                    }
                }
                text = joined.trim().to_string();
            }
        }

        if !text.is_empty() {
            lines.push(LyricLine {
                time: Duration::from_millis(time_ms),
                text,
            });
        }
    }

    lines.sort_by_key(|l| l.time);
    if lines.iter().any(|l| !l.time.is_zero()) {
        debug!("LyricsPlus v2 khớp synced ({} dòng)", lines.len());
        TrackLyrics::Synced(lines)
    } else {
        TrackLyrics::NotFound
    }
}

/// Nguồn #4: Better Lyrics (TTML từ Apple Music).
async fn fetch_from_better_lyrics(
    http_client: &reqwest::Client,
    title: &str,
    artist: Option<&str>,
    duration: Option<Duration>,
) -> TrackLyrics {
    let Some(art) = artist.filter(|s| !s.is_empty()) else {
        return TrackLyrics::NotFound;
    };
    let mut url = format!(
        "https://lyrics-api.boidu.dev/getLyrics?s={}&a={}",
        url_encode(title),
        url_encode(art)
    );
    if let Some(d) = duration {
        url.push_str(&format!("&d={}", d.as_secs()));
    }

    let resp = match http_client
        .get(&url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(body) = resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return TrackLyrics::NotFound;
    };
    let Some(ttml) = json.get("ttml").and_then(|v| v.as_str()) else {
        return TrackLyrics::NotFound;
    };
    let lines = parse_ttml_lines(ttml);
    if !lines.is_empty() {
        debug!("Better Lyrics TTML khớp synced ({} dòng)", lines.len());
        TrackLyrics::Synced(lines)
    } else {
        TrackLyrics::NotFound
    }
}

/// Nguồn #5 (Fallback cuối): lyrics.ovh (lời thuần không timestamp).
async fn fetch_from_lyrics_ovh(
    http_client: &reqwest::Client,
    title: &str,
    artist: Option<&str>,
) -> TrackLyrics {
    let Some(art) = artist.filter(|s| !s.is_empty()) else {
        return TrackLyrics::NotFound;
    };
    let url = format!(
        "https://api.lyrics.ovh/v1/{}/{}",
        url_encode_path(art),
        url_encode_path(title)
    );
    let resp = match http_client
        .get(&url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return TrackLyrics::NotFound,
    };
    let Ok(body) = resp.text().await else {
        return TrackLyrics::NotFound;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
        return TrackLyrics::NotFound;
    };
    let Some(raw) = json.get("lyrics").and_then(|v| v.as_str()) else {
        return TrackLyrics::NotFound;
    };
    let lines: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if !lines.is_empty() {
        TrackLyrics::Plain(lines)
    } else {
        TrackLyrics::NotFound
    }
}

/// Tìm lời bài hát đồng bộ song song từ 5 nguồn (LRCLIB + Kugou + LyricsPlus v2 + Better Lyrics TTML + lyrics.ovh)
/// kèm bộ nhớ đệm RAM giúp phản hồi cực nhanh và tỷ lệ khớp cực cao cho cả nhạc Việt lẫn Quốc tế.
pub async fn fetch_lyrics(
    http_client: &reqwest::Client,
    raw_title: &str,
    raw_artist: Option<&str>,
    duration: Option<Duration>,
) -> TrackLyrics {
    let (title, artist_opt) = split_title_artist(raw_title, raw_artist);
    let primary_artist = artist_opt.as_deref().map(extract_primary_artist);
    let primary_ref = primary_artist.as_deref().filter(|s| !s.is_empty());

    let cache_key = format!(
        "{}|{}|{}",
        title.to_lowercase(),
        primary_ref.unwrap_or("").to_lowercase(),
        duration.map(|d| d.as_secs()).unwrap_or(0)
    );

    if let Ok(cache) = lyrics_cache().lock() {
        if let Some(hit) = cache.get(&cache_key) {
            debug!("Lyrics cache hit cho '{}'", title);
            return hit.clone();
        }
    }

    // Bắn song song 4 nguồn Synced mạnh nhất cùng lúc (~0.5–2.5s)
    let (lrclib_res, kugou_res, plus_res, better_res) = tokio::join!(
        fetch_from_lrclib(http_client, &title, primary_ref, duration),
        fetch_from_kugou(http_client, &title, primary_ref, duration),
        fetch_from_lyricsplus(http_client, &title, primary_ref, duration),
        fetch_from_better_lyrics(http_client, &title, primary_ref, duration),
    );

    // Ưu tiên Synced theo thứ tự: LRCLIB -> Kugou -> LyricsPlus v2 -> Better Lyrics
    let mut best = TrackLyrics::NotFound;
    let mut best_source = "none";

    for (src, res) in [
        ("LRCLIB", lrclib_res),
        ("Kugou", kugou_res),
        ("LyricsPlus", plus_res),
        ("BetterLyrics", better_res),
    ] {
        match res {
            TrackLyrics::Synced(lines) => {
                best = TrackLyrics::Synced(lines);
                best_source = src;
                break;
            }
            TrackLyrics::Plain(lines) if matches!(best, TrackLyrics::NotFound) => {
                best = TrackLyrics::Plain(lines);
                best_source = src;
            }
            _ => {}
        }
    }

    // Nếu 4 nguồn trên đều không có -> fallback cuối sang lyrics.ovh (lời tĩnh)
    if matches!(best, TrackLyrics::NotFound) {
        let ovh = fetch_from_lyrics_ovh(http_client, &title, primary_ref).await;
        if !matches!(ovh, TrackLyrics::NotFound) {
            best = ovh;
            best_source = "lyrics.ovh";
        }
    }

    if !matches!(best, TrackLyrics::NotFound) {
        info!("Lyrics khớp từ nguồn [{}] cho '{}'", best_source, title);
    }

    if let Ok(mut cache) = lyrics_cache().lock() {
        if cache.len() >= 100 {
            cache.clear();
        }
        cache.insert(cache_key, best.clone());
    }

    best
}

/// Ký tự dòng trống vô hình trong blockquote để giữ khung Lyrics gọn gàng tối thiểu 4 dòng.
const EMPTY_QUOTE_LINE: &str = "> \u{2800}";

/// Dựng khung Karaoke hiển thị ĐẦY ĐỦ 100% lời bài hát (không cắt bớt bằng dấu `…`).
/// Trả về `(index_dòng_đang_hát, nội_dung_markdown)`.
pub fn render_synced_window(lines: &[LyricLine], position: Duration) -> (Option<usize>, String) {
    if lines.is_empty() {
        return (None, pad_to_four_lines(vec![]));
    }

    // Tìm dòng cuối cùng có timestamp <= position bằng Binary Search O(log N) (cộng bù 350ms độ trễ mạng Discord)
    let adjusted = position + Duration::from_millis(350);
    let idx_after = lines.partition_point(|l| l.time <= adjusted);
    let current_idx = idx_after.checked_sub(1);

    let mut out: Vec<String> = Vec::with_capacity(4);
    match current_idx {
        None => {
            out.push("> *··· Đang vào nhạc dạo, chờ em chút xíu nha ···*".to_string());
            for line in lines.iter().take(3) {
                out.push(format!("> *{}*", line.text));
            }
        }
        Some(idx) => {
            if idx > 0 {
                out.push(format!("> *{}*", lines[idx - 1].text));
            } else {
                out.push(EMPTY_QUOTE_LINE.to_string());
            }
            out.push(format!("> **▸ {}**", lines[idx].text));
            if let Some(next1) = lines.get(idx + 1) {
                out.push(format!("> *{}*", next1.text));
            }
            if let Some(next2) = lines.get(idx + 2) {
                out.push(format!("> *{}*", next2.text));
            }
        }
    }

    (current_idx, pad_to_four_lines(out))
}

/// Đảm bảo mọi khối Lyrics (đang tải, không tìm thấy, lời tĩnh, lời đồng bộ) luôn có đúng 4 dòng.
pub fn pad_to_four_lines(mut lines: Vec<String>) -> String {
    lines.truncate(4);
    while lines.len() < 4 {
        lines.push(EMPTY_QUOTE_LINE.to_string());
    }
    lines.join("\n")
}

/// Format 1 dòng thông báo trạng thái Lyrics thành khối cố định 4 dòng.
pub fn format_status_block(status_line: &str) -> String {
    pad_to_four_lines(vec![format!("> *{status_line}*")])
}

/// Format lời tĩnh (plain lyrics) thành khối 4 dòng đầy đủ không cắt chữ.
pub fn format_plain_block(lines: &[String]) -> String {
    let mut out: Vec<String> = lines.iter().take(3).map(|l| format!("> *{l}*")).collect();
    while out.len() < 3 {
        out.push(EMPTY_QUOTE_LINE.to_string());
    }
    out.push("> *(Lời tĩnh — chưa có mốc thời gian)*".to_string());
    pad_to_four_lines(out)
}
