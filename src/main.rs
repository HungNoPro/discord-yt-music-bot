mod autoplay;
mod commands;
mod crossfade;
mod events;
mod ffmpeg_source;
mod lyrics;
mod panel;
mod settings;
mod sponsorblock;
mod spotify;
mod state;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use songbird::{Config as SongbirdConfig, SerenityInit};
use tracing::{error, info, warn};

use crate::settings::SettingsStore;
use crate::state::{Data, Error, GuildSessionRegistry, GuildVolumeRegistry, IdleTimerRegistry};

/// Dừng màn hình console khi chạy trực tiếp file .exe để người dùng kịp đọc lỗi.
fn pause_before_exit() {
    print!("\nNhấn Enter để đóng cửa sổ...");
    let _ = io::stdout().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
}

/// Bổ sung thư mục WinGet Links và thư mục cạnh file .exe vào PATH trên Windows
/// giúp nhận diện ngay yt-dlp / ffmpeg mới cài mà không cần khởi động lại máy.
fn augment_windows_path() {
    let mut extra_paths: Vec<PathBuf> = Vec::new();

    if let Ok(exe_path) = env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            extra_paths.push(exe_dir.to_path_buf());
        }
    }

    if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
        let winget_links = PathBuf::from(&local_app_data)
            .join("Microsoft")
            .join("WinGet")
            .join("Links");
        if winget_links.exists() {
            extra_paths.push(winget_links);
        }
    }

    if extra_paths.is_empty() {
        return;
    }

    let existing = env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<PathBuf> = env::split_paths(&existing).collect();
    for p in extra_paths {
        if !paths.iter().any(|existing_p| existing_p == &p) {
            paths.push(p);
        }
    }
    if let Ok(joined) = env::join_paths(paths) {
        env::set_var("PATH", joined);
    }
}

/// Nạp file .env từ thư mục hiện tại và cả thư mục chứa file .exe.
fn load_env_files() -> PathBuf {
    let _ = dotenvy::dotenv();

    let exe_env = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(".env")))
        .unwrap_or_else(|| PathBuf::from(".env"));

    if exe_env.exists() {
        let _ = dotenvy::from_path(&exe_env);
    }

    exe_env
}

/// Lấy DISCORD_TOKEN từ môi trường / .env, hoặc hỏi trực tiếp trên console và tự lưu lại.
fn resolve_discord_token(default_env_path: &PathBuf) -> String {
    if let Ok(token) = env::var("DISCORD_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() && trimmed != "your_discord_bot_token_here" {
            return trimmed.to_string();
        }
    }

    println!("============================================================");
    println!("🎵 Discord YouTube Music Bot (Rust) - Thiết lập lần đầu");
    println!("============================================================");
    print!("🔑 Dán DISCORD_TOKEN của anh vào đây rồi nhấn Enter: ");
    let _ = io::stdout().flush();

    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_ok() {
        let token = input.trim().to_string();
        if !token.is_empty() {
            let env_content = format!(
                "DISCORD_TOKEN={token}\nIDLE_TIMEOUT_SECS=300\nRUST_LOG=discord_yt_music_bot=info,songbird=warn\n"
            );
            if fs::write(default_env_path, env_content).is_ok() {
                println!(
                    "✅ Đã tự động lưu token vào: {}\n",
                    default_env_path.display()
                );
            }
            return token;
        }
    }

    error!("Chưa nhập DISCORD_TOKEN!");
    pause_before_exit();
    std::process::exit(1);
}

/// Kiểm tra sự tồn tại của `yt-dlp` và `ffmpeg` trong PATH khi khởi động.
fn verify_external_binaries() -> Result<(), String> {
    let mut missing = Vec::new();

    match Command::new("yt-dlp").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            info!("✅ Đã tìm thấy yt-dlp phiên bản: {}", ver);
        }
        _ => missing.push("yt-dlp"),
    }

    match Command::new("ffmpeg").arg("-version").output() {
        Ok(out) if out.status.success() => {
            let first_line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("unknown")
                .to_string();
            info!("✅ Đã tìm thấy ffmpeg: {}", first_line);
        }
        _ => missing.push("ffmpeg"),
    }

    if !missing.is_empty() {
        return Err(format!(
            "Thiếu công cụ bắt buộc trong PATH: {}. Hãy cài đặt trên Windows bằng lệnh:\n  winget install yt-dlp.yt-dlp Gyan.FFmpeg",
            missing.join(", ")
        ));
    }

    Ok(())
}

/// Tự động rời kênh voice nếu tất cả người dùng đã thoát, hoặc dọn trạng thái nếu bot bị ngắt kết nối thủ công.
async fn handle_voice_state_update(
    ctx: &serenity::Context,
    old: &Option<serenity::VoiceState>,
    new: &serenity::VoiceState,
    data: &Data,
) {
    let Some(guild_id) = new.guild_id.or_else(|| old.as_ref().and_then(|o| o.guild_id)) else {
        return;
    };

    // Nếu chính bot bị kick/ngắt khỏi kênh voice thủ công -> xóa sạch hàng chờ, dọn Songbird & đóng Panel
    let bot_id = ctx.cache.current_user().id;
    if new.user_id == bot_id && new.channel_id.is_none() {
        data.idle_timers.cancel(guild_id).await;
        if let Some(manager) = songbird::get(ctx).await {
            if let Some(call_lock) = manager.get(guild_id) {
                let mut call = call_lock.lock().await;
                call.queue().stop();
                call.stop();
            }
            let _ = manager.remove(guild_id).await;
        }
        panel::close_session_panel(
            &ctx.http,
            guild_id,
            &data.sessions,
            "Em bị kick khỏi phòng mất rùi :(((",
        )
        .await;
        return;
    }

    let Some(manager) = songbird::get(ctx).await else {
        return;
    };

    let Some(call_lock) = manager.get(guild_id) else {
        return;
    };

    let bot_channel_id = {
        let call = call_lock.lock().await;
        call.current_channel().map(|c| serenity::ChannelId::new(c.0.get()))
    };

    let Some(bot_channel_id) = bot_channel_id else {
        return;
    };

    let human_count = ctx.cache.guild(guild_id).map(|guild| {
        guild
            .voice_states
            .values()
            .filter(|vs| vs.channel_id == Some(bot_channel_id))
            .filter(|vs| {
                vs.member
                    .as_ref()
                    .map(|m| !m.user.bot)
                    .unwrap_or_else(|| {
                        guild
                            .members
                            .get(&vs.user_id)
                            .map(|m| !m.user.bot)
                            .unwrap_or(true)
                    })
            })
            .count()
    });

    if human_count == Some(0) {
        info!(
            "Không còn ai trong kênh voice tại guild {}. Bot sẽ dừng nhạc và rời kênh.",
            guild_id
        );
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
            "Phòng voice vắng tanh không còn ai nghe nữa, em cất nhạc rồi rời kênh đây ạ.",
        )
        .await;
        if let Err(err) = manager.leave(guild_id).await {
            warn!("Lỗi khi tự động rời kênh trống tại guild {}: {:?}", guild_id, err);
        }
    }
}

async fn event_handler(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    _framework: poise::FrameworkContext<'_, Data, Error>,
    data: &Data,
) -> Result<(), Error> {
    match event {
        serenity::FullEvent::VoiceStateUpdate { old, new } => {
            handle_voice_state_update(ctx, old, new, data).await;
        }
        serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(comp),
        } => {
            commands::music::handle_button(ctx, comp, data).await;
        }
        _ => {}
    }
    Ok(())
}

fn main() {
    let worker_threads: usize = env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n >= 1)
        .unwrap_or_else(|| {
            if cfg!(target_os = "linux") {
                2
            } else {
                4
            }
        });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
        .expect("Không thể khởi tạo Tokio runtime");

    rt.block_on(async_main());
}

async fn async_main() {
    augment_windows_path();
    let exe_env_path = load_env_files();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "discord_yt_music_bot=info,songbird=warn".into()),
        )
        .init();

    if let Err(err) = verify_external_binaries() {
        error!("{}", err);
        pause_before_exit();
        std::process::exit(1);
    }

    let token = resolve_discord_token(&exe_env_path);

    let idle_timeout_secs: u64 = env::var("IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);

    let intents =
        serenity::GatewayIntents::non_privileged() | serenity::GatewayIntents::GUILD_VOICE_STATES;

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            event_handler: |ctx, event, framework, data| {
                Box::pin(event_handler(ctx, event, framework, data))
            },
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                info!(
                    "🚀 Bot đã đăng nhập với tên: {} (đang có mặt tại {} máy chủ)",
                    ready.user.name,
                    ready.guilds.len()
                );
                info!(
                    "🔗 Link mời bot chuẩn (đủ quyền Voice + Status): https://discord.com/oauth2/authorize?client_id={}&permissions=281511679941632&integration_type=0&scope=bot+applications.commands",
                    ready.user.id
                );
                poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                info!("✅ Đã đăng ký toàn bộ Slash Commands thành công!");

                let settings = SettingsStore::load_default();

                // Tự động lấy ID chủ bot từ Discord Application Info (hoặc biến môi trường BOT_OWNER_ID nếu có)
                let owner_id = env::var("BOT_OWNER_ID")
                    .ok()
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(serenity::UserId::new)
                    .or_else(|| None);
                let owner_id = match owner_id {
                    Some(id) => Some(id),
                    None => match ctx.http.get_current_application_info().await {
                        Ok(app_info) => app_info
                            .owner
                            .map(|u| u.id)
                            .or_else(|| app_info.team.map(|t| t.owner_user_id)),
                        Err(_) => None,
                    },
                };
                if let Some(oid) = owner_id {
                    info!("👑 Đã nhận diện chủ bot: <@{}>", oid.get());
                }

                Ok(Data {
                    http_client: reqwest::Client::new(),
                    idle_timers: IdleTimerRegistry::new(),
                    guild_volumes: GuildVolumeRegistry::new(settings.clone()),
                    sessions: GuildSessionRegistry::new(settings),
                    idle_timeout: Duration::from_secs(idle_timeout_secs),
                    owner_id,
                })
            })
        })
        .build();

    let songbird_config = SongbirdConfig::default()
        .gateway_timeout(Some(Duration::from_secs(20).into()))
        .preallocated_tracks(2);

    let mut client = match serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .register_songbird_from_config(songbird_config)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            error!("Không thể khởi tạo Serenity client: {:?}", err);
            pause_before_exit();
            std::process::exit(1);
        }
    };

    let shard_manager = client.shard_manager.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("Đang tắt bot an toàn...");
            shard_manager.shutdown_all().await;
        }
    });

    if let Err(err) = client.start().await {
        error!("Lỗi chạy Discord client: {:?}", err);
        pause_before_exit();
    }
}
