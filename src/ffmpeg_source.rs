use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::input::core::io::{MediaSource, ReadOnlySource};
use songbird::input::{AudioStream, AudioStreamError, AuxMetadata, ChildContainer, Compose, Input};
use tokio::process::Command as TokioCommand;

/// Nguồn âm thanh lazy dùng `yt-dlp` lấy URL stream rồi giải mã qua `ffmpeg` thành Ogg/Opus 48kHz.
/// Dùng cho SoundCloud (vốn phát HLS multi-frame ADTS AAC mà Symphonia 0.5 không giải mã trực tiếp được).
pub struct FfmpegYtdlSource {
    query: String,
    start_at: Option<Duration>,
    stream_url: Option<String>,
    metadata: Option<AuxMetadata>,
}

impl FfmpegYtdlSource {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            start_at: None,
            stream_url: None,
            metadata: None,
        }
    }

    /// Tạo nguồn `ffmpeg` tua thẳng tới mốc `start_at` (dùng làm fallback khi stream gốc không hỗ trợ seek).
    pub fn new_at(query: impl Into<String>, start_at: Duration) -> Self {
        Self {
            query: query.into(),
            start_at: Some(start_at),
            stream_url: None,
            metadata: None,
        }
    }

    async fn resolve(&mut self) -> Result<(String, AuxMetadata), AudioStreamError> {
        if let (Some(url), Some(meta)) = (&self.stream_url, &self.metadata) {
            return Ok((url.clone(), meta.clone()));
        }

        let output = TokioCommand::new("yt-dlp")
            .args([
                "--no-warnings",
                "--no-playlist",
                "-j",
                "-f",
                "ba[abr>0][vcodec=none]/best",
                &self.query,
            ])
            .output()
            .await
            .map_err(|e| AudioStreamError::Fail(Box::new(e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AudioStreamError::Fail(
                format!("yt-dlp lỗi khi lấy SoundCloud stream: {}", stderr.trim()).into(),
            ));
        }

        let first_line = String::from_utf8_lossy(&output.stdout)
            .lines()
            .find(|l| !l.trim().is_empty())
            .ok_or_else(|| {
                AudioStreamError::Fail(
                    format!("Không tìm thấy kết quả cho '{}'", self.query).into(),
                )
            })?
            .to_string();

        let json: serde_json::Value = serde_json::from_str(&first_line)
            .map_err(|e| AudioStreamError::Fail(Box::new(e)))?;

        let stream_url = json
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                AudioStreamError::Fail("yt-dlp không trả về URL luồng âm thanh.".into())
            })?
            .to_string();

        let duration = json
            .get("duration")
            .and_then(|v| v.as_f64())
            .filter(|&d| d.is_finite() && d >= 0.0)
            .map(|d| Duration::from_secs(d.round() as u64));

        let meta = AuxMetadata {
            track: json
                .get("track")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            artist: json
                .get("artist")
                .or_else(|| json.get("uploader"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            album: json
                .get("album")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            date: json
                .get("upload_date")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            channels: Some(2),
            channel: json
                .get("uploader")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            start_time: None,
            duration,
            sample_rate: Some(48_000),
            source_url: json
                .get("webpage_url")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            title: json
                .get("title")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            thumbnail: json
                .get("thumbnail")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
        };

        self.stream_url = Some(stream_url.clone());
        self.metadata = Some(meta.clone());
        Ok((stream_url, meta))
    }
}

#[serenity::async_trait]
impl Compose for FfmpegYtdlSource {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let (stream_url, _) = self.resolve().await?;

        let mut args: Vec<String> = vec![
            "-nostdin".into(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-threads".into(),
            "1".into(),
            "-filter_threads".into(),
            "1".into(),
        ];
        if let Some(offset) = self.start_at {
            if !offset.is_zero() {
                args.push("-ss".into());
                args.push(format!("{:.3}", offset.as_secs_f64()));
            }
        }
        args.extend([
            "-i".into(),
            stream_url,
            "-vn".into(),
            "-f".into(),
            "ogg".into(),
            "-c:a".into(),
            "libopus".into(),
            "-compression_level".into(),
            "2".into(),
            "-frame_duration".into(),
            "20".into(),
            "-application".into(),
            "audio".into(),
            "-b:a".into(),
            "128k".into(),
            "-ar".into(),
            "48000".into(),
            "-ac".into(),
            "2".into(),
            "pipe:1".into(),
        ]);

        let child = StdCommand::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| AudioStreamError::Fail(Box::new(e)))?;

        let container = ChildContainer::from(child);
        Ok(AudioStream {
            input: Box::new(ReadOnlySource::new(container)) as Box<dyn MediaSource>,
        })
    }

    fn should_create_async(&self) -> bool {
        true
    }

    async fn aux_metadata(&mut self) -> Result<AuxMetadata, AudioStreamError> {
        let (_, meta) = self.resolve().await?;
        Ok(meta)
    }
}

impl From<FfmpegYtdlSource> for Input {
    fn from(val: FfmpegYtdlSource) -> Self {
        Input::Lazy(Box::new(val))
    }
}
