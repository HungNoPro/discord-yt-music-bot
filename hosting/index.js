// Bộ khởi động bot Rust trên hosting Node.js 24 (ENDHOST / Pterodactyl Linux x64 & ARM64)
// Tự nhận diện kiến trúc CPU (x64 / arm64), distro (Alpine musl / glibc),
// tự kích hoạt Node.js làm JS runtime cho yt-dlp và tự nạp cookies.txt nếu có.

const fs = require("node:fs");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");
const { Readable } = require("node:stream");
const { finished } = require("node:stream/promises");

const REPO = "HungNoPro/discord-yt-music-bot";
const ARCH = process.arch; // "x64" hoặc "arm64"
const IS_ARM64 = ARCH === "arm64";
const IS_ALPINE = fs.existsSync("/etc/alpine-release");

const BIN_DIR = path.join(__dirname, "bin", ARCH);
const TMP_DIR = path.join(__dirname, "tmp");
const CONFIG_DIR = path.join(__dirname, ".config", "yt-dlp");
const COOKIES_FILE = path.join(__dirname, "cookies.txt");
const BOT_BIN = path.join(BIN_DIR, "discord-yt-music-bot");
const YTDLP_BIN = path.join(BIN_DIR, "yt-dlp");
const FFMPEG_BIN = path.join(BIN_DIR, "ffmpeg");

const BOT_URL = IS_ARM64
  ? `https://github.com/${REPO}/releases/latest/download/discord-yt-music-bot-linux-arm64`
  : `https://github.com/${REPO}/releases/latest/download/discord-yt-music-bot-linux`;

const YTDLP_ASSET = IS_ALPINE
  ? (IS_ARM64 ? "yt-dlp_musllinux_aarch64" : "yt-dlp_musllinux")
  : (IS_ARM64 ? "yt-dlp_linux_aarch64" : "yt-dlp_linux");
const YTDLP_URL = `https://github.com/yt-dlp/yt-dlp/releases/latest/download/${YTDLP_ASSET}`;

const FFMPEG_URL = IS_ARM64
  ? "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-linux-arm64"
  : "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-linux-x64";

const RUN_ENV = {
  ...process.env,
  PATH: `${BIN_DIR}:${process.env.PATH || ""}`,
  TMPDIR: TMP_DIR,
  TEMP: TMP_DIR,
  TMP: TMP_DIR,
  XDG_CONFIG_HOME: path.join(__dirname, ".config"),
};

function isValidElf(filePath) {
  try {
    const fd = fs.openSync(filePath, "r");
    const buf = Buffer.alloc(4);
    fs.readSync(fd, buf, 0, 4, 0);
    fs.closeSync(fd);
    return buf[0] === 0x7f && buf[1] === 0x45 && buf[2] === 0x4c && buf[3] === 0x46;
  } catch {
    return false;
  }
}

function testExec(binPath, args) {
  if (!isValidElf(binPath)) return { ok: false, reason: "invalid ELF" };
  const res = spawnSync(binPath, args, { env: RUN_ENV, encoding: "utf8" });
  if (res.status === 0) {
    return { ok: true, out: (res.stdout || "").trim().split("\n")[0] };
  }
  const detail = res.error ? res.error.message : (res.stderr || res.stdout || `exit ${res.status}`).trim();
  return { ok: false, reason: detail };
}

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

function resolveNetscapeCookies() {
  if (!fs.existsSync(COOKIES_FILE) || fs.statSync(COOKIES_FILE).size <= 20) {
    return null;
  }
  const raw = fs.readFileSync(COOKIES_FILE, "utf8").trim();
  // Nếu người dùng xuất nhầm định dạng JSON (Cookie-Editor, v.v.) -> tự động chuyển sang chuẩn Netscape cho yt-dlp!
  if (raw.startsWith("[") || raw.startsWith("{")) {
    try {
      const parsed = JSON.parse(raw);
      const list = Array.isArray(parsed) ? parsed : (parsed.cookies || []);
      if (Array.isArray(list) && list.length > 0) {
        const netscapeLines = ["# Netscape HTTP Cookie File"];
        for (const c of list) {
          if (!c || !c.domain || !c.name) continue;
          const domain = String(c.domain);
          const includeSub = domain.startsWith(".") ? "TRUE" : "FALSE";
          const cookiePath = c.path ? String(c.path) : "/";
          const secure = c.secure ? "TRUE" : "FALSE";
          const expiry = c.expirationDate ? Math.floor(Number(c.expirationDate)) : 0;
          const name = String(c.name).replace(/[\t\r\n]/g, "");
          const value = String(c.value ?? "").replace(/[\t\r\n]/g, "");
          netscapeLines.push(`${domain}\t${includeSub}\t${cookiePath}\t${secure}\t${expiry}\t${name}\t${value}`);
        }
        const convertedPath = path.join(CONFIG_DIR, "cookies.netscape.txt");
        fs.writeFileSync(convertedPath, netscapeLines.join("\n") + "\n", "utf8");
        console.log(`[ENDHOST] Da tu dong chuyen cookies.txt (JSON -> Netscape, ${netscapeLines.length - 1} cookies).`);
        return convertedPath;
      }
    } catch (err) {
      console.error("[ENDHOST] Khong chuyen doi duoc cookies.txt JSON:", err.message);
    }
  }
  return COOKIES_FILE;
}

function writeYtdlpConfig() {
  fs.mkdirSync(CONFIG_DIR, { recursive: true });
  const lines = [
    `--js-runtimes node:${process.execPath}`,
  ];
  const activeCookies = resolveNetscapeCookies();
  if (activeCookies) {
    lines.push(`--cookies ${activeCookies}`);
    console.log("[ENDHOST] Da kich hoat cookies.txt cho yt-dlp (vuot chan YouTube Datacenter).");
  } else {
    console.log("[ENDHOST] Chua co cookies.txt — neu YouTube bao 'Sign in to confirm you're not a bot', hay upload cookies.txt vao thu muc goc roi Restart.");
  }
  fs.writeFileSync(path.join(CONFIG_DIR, "config"), lines.join("\n") + "\n", "utf8");
}

async function ensureBinaries() {
  fs.mkdirSync(BIN_DIR, { recursive: true });
  fs.mkdirSync(TMP_DIR, { recursive: true });
  const forceUpdate = process.env.AUTO_UPDATE === "1";

  if (forceUpdate || !isValidElf(BOT_BIN)) {
    await downloadFile(BOT_URL, BOT_BIN, `discord-yt-music-bot (Linux ${ARCH})`);
  }

  let ytdlpCheck = testExec(YTDLP_BIN, ["--version"]);
  if (!ytdlpCheck.ok) {
    console.log(`[ENDHOST] yt-dlp chua chay duoc (${ytdlpCheck.reason}) -> dang tai ${YTDLP_ASSET}...`);
    await downloadFile(YTDLP_URL, YTDLP_BIN, YTDLP_ASSET);
    ytdlpCheck = testExec(YTDLP_BIN, ["--version"]);
    if (ytdlpCheck.ok) {
      console.log(`[ENDHOST] yt-dlp san sang: ${ytdlpCheck.out}`);
    } else {
      console.error(`[ENDHOST] Canh bao: yt-dlp van bao loi sau khi tai: ${ytdlpCheck.reason}`);
    }
  } else {
    console.log(`[ENDHOST] yt-dlp san sang: ${ytdlpCheck.out}`);
  }

  let ffmpegCheck = testExec(FFMPEG_BIN, ["-version"]);
  if (!ffmpegCheck.ok) {
    await downloadFile(FFMPEG_URL, FFMPEG_BIN, `ffmpeg (Linux ${ARCH})`);
    ffmpegCheck = testExec(FFMPEG_BIN, ["-version"]);
  }
  if (ffmpegCheck.ok) {
    console.log(`[ENDHOST] ffmpeg san sang: ${ffmpegCheck.out}`);
  }

  for (const bin of [BOT_BIN, YTDLP_BIN, FFMPEG_BIN]) {
    fs.chmodSync(bin, 0o755);
  }
}

async function main() {
  console.log(
    `[ENDHOST] He thong: ${process.platform} / ${ARCH} (${IS_ALPINE ? "Alpine musl" : "glibc"}) | Node ${process.version}`
  );

  if (!fs.existsSync(path.join(__dirname, ".env")) && !process.env.DISCORD_TOKEN) {
    console.error("[ENDHOST] Thieu file .env hoac bien moi truong DISCORD_TOKEN!");
    console.error("[ENDHOST] Hay tao file .env trong thu muc goc voi noi dung:");
    console.error("          DISCORD_TOKEN=token_bot_cua_ban");
    process.exit(1);
  }

  await ensureBinaries();
  writeYtdlpConfig();

  console.log("[ENDHOST] Dang khoi chay Discord Music Bot...");
  const child = spawn(BOT_BIN, [], {
    cwd: __dirname,
    stdio: "inherit",
    env: RUN_ENV,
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
