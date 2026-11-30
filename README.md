# Discord Music Bot (Rust)

Bot phát nhạc Discord nhẹ, chạy độc lập bằng 1 file `.exe` trên Windows. Hỗ trợ **YouTube**, **YouTube Music**, **SoundCloud**, **Spotify**, **Lyrics đồng bộ 5 nguồn**, **SponsorBlock**, **Crossfade** và **Autoplay**.

## Yêu cầu (Windows)
Cài sẵn `yt-dlp` và `ffmpeg` trong `PATH`:
```powershell
winget install yt-dlp.yt-dlp Gyan.FFmpeg
```

## Cách chạy nhanh
1. Mở file `dist\discord-yt-music-bot.exe`.
2. Lần chạy đầu tiên, dán `DISCORD_TOKEN` vào cửa sổ console (bot tự lưu vào `.env`).
3. Copy dòng **Link mời bot** in trên console để mời bot vào máy chủ Discord.

## Lệnh chính
| Lệnh | Chức năng |
|---|---|
| `/play <tên bài / link>` | Phát nhạc hoặc thêm Playlist / Mix / Spotify / SoundCloud |
| `/skip` `/pause` `/resume` `/stop` | Bỏ qua, tạm dừng, tiếp tục, dừng & rời kênh |
| `/loop` `/shuffle` `/volume <0-200>` | Lặp bài, xáo trộn hàng đợi, chỉnh âm lượng |
| `/queue` `/nowplaying` | Xem hàng đợi / bài đang phát (chỉ mình bạn thấy) |
| `/lyrics` | Bật/tắt lời bài hát thời gian thực ngay trên Panel |
| `/autoplay` | Bật/tắt tự động phát bài liên quan khi hết hàng đợi |
| `/crossfade <0-12>` | Chỉnh số giây chuyển bài mượt (`0` = tắt, mặc định `5s`) |
| `/sponsorblock` | Bật/tắt tự động tua qua đoạn không phải nhạc trên MV |

## Lưu trữ cấu hình
- `.env`: lưu `DISCORD_TOKEN` và `IDLE_TIMEOUT_SECS` (mặc định `300s`).
- `settings.json`: tự động tạo cạnh file `.exe` để nhớ cài đặt riêng từng server (`volume`, `crossfade`, `autoplay`, `sponsorblock`, `lyrics`).

## Tự biên dịch từ mã nguồn
```powershell
cargo build --release
```
File thực thi sau khi build nằm tại `target\release\discord-yt-music-bot.exe`.
