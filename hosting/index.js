// Bộ khởi động bot Rust trên hosting Node.js 24 (ENDHOST / Pterodactyl Linux x86_64)
// Không cần npm install — dùng sẵn fetch & child_process tích hợp trong Node.js 24.

const fs = require("node:fs");
const path = require("node:path");
const { spawn } = require("node:child_process");
const { Readable } = require("node:stream");
const { finished } = require("node:stream/promises");

const REPO = "HungNoPro/discord-yt-music-bot";
const BIN_DIR = path.join(__dirname, "bin");
const BOT_BIN = path.join(BIN_DIR, "discord-yt-music-bot");
const YTDLP_BIN = path.join(BIN_DIR, "yt-dlp");
const FFMPEG_BIN = path.join(BIN_DIR, "ffmpeg");

const BOT_URL = `https://github.com/${REPO}/releases/latest/download/discord-yt-music-bot-linux`;
const YTDLP_URL = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";
const FFMPEG_URL = "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-linux-x64";

async function downloadFile(url, dest, label) {
  console.log(`[ENDHOST] Dang tai ${label}...`);
  const res = await fetch(url, {
    redirect: "follow",
    headers: { "User-Agent": "discord-yt-music-bot-launcher" },
  });
  if (!res.ok || !res.body) {
    throw new Error(`Khong tai duoc ${label} (HTTP ${res.status}): ${url}`);
  }
  const tmp = `${dest}.tmp`;
  const fileStream = fs.createWriteStream(tmp);
  await finished(Readable.fromWeb(res.body).pipe(fileStream));
  fs.renameSync(tmp, dest);
  fs.chmodSync(dest, 0o755);
  const sizeMb = (fs.statSync(dest).size / (1024 * 1024)).toFixed(1);
  console.log(`[ENDHOST] Da tai xong ${label} (${sizeMb} MB).`);
}

async function ensureBinaries() {
  fs.mkdirSync(BIN_DIR, { recursive: true });
  const forceUpdate = process.env.AUTO_UPDATE === "1";

  if (forceUpdate || !fs.existsSync(BOT_BIN)) {
    await downloadFile(BOT_URL, BOT_BIN, "discord-yt-music-bot (Linux)");
  }
  if (!fs.existsSync(YTDLP_BIN)) {
    await downloadFile(YTDLP_URL, YTDLP_BIN, "yt-dlp (Linux)");
  }
  if (!fs.existsSync(FFMPEG_BIN)) {
    await downloadFile(FFMPEG_URL, FFMPEG_BIN, "ffmpeg (Linux)");
  }

  for (const bin of [BOT_BIN, YTDLP_BIN, FFMPEG_BIN]) {
    fs.chmodSync(bin, 0o755);
  }
}

async function main() {
  if (!fs.existsSync(path.join(__dirname, ".env")) && !process.env.DISCORD_TOKEN) {
    console.error("[ENDHOST] Thieu file .env hoac bien moi truong DISCORD_TOKEN!");
    console.error("[ENDHOST] Hay tao file .env trong thu muc goc voi noi dung:");
    console.error("          DISCORD_TOKEN=token_bot_cua_ban");
    process.exit(1);
  }

  await ensureBinaries();

  console.log("[ENDHOST] Dang khoi chay Discord Music Bot...");
  const child = spawn(BOT_BIN, [], {
    cwd: __dirname,
    stdio: "inherit",
    env: {
      ...process.env,
      PATH: `${BIN_DIR}:${process.env.PATH || ""}`,
    },
  });

  const forwardSignal = (sig) => {
    if (!child.killed) child.kill(sig);
  };
  process.on("SIGINT", () => forwardSignal("SIGINT"));
  process.on("SIGTERM", () => forwardSignal("SIGTERM"));

  child.on("exit", (code, signal) => {
    console.log(`[ENDHOST] Bot da dung (code=${code}, signal=${signal}).`);
    process.exit(code ?? 0);
  });
}

main().catch((err) => {
  console.error("[ENDHOST] Loi khoi dong:", err);
  process.exit(1);
});
