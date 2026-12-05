// Bộ khởi động bot Rust trên hosting Node.js 24 (ENDHOST / Pterodactyl Linux x64 & ARM64)
// Dùng QuickJS (~2.4 MB, ~10 MB RAM) làm JS runtime cho yt-dlp thay cho Node.js V8 nặng nề
// giúp không bị vọt CPU/RAM & không bị host ngắt container khi lấy link nhạc YouTube!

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
const YTDLP_DIR = path.join(BIN_DIR, "yt-dlp-onedir");
const YTDLP_MARKER = path.join(YTDLP_DIR, ".ready");
const FFMPEG_BIN = path.join(BIN_DIR, "ffmpeg");
const QJS_BIN = path.join(BIN_DIR, "qjs");

const BOT_URL = IS_ARM64
  ? `https://github.com/${REPO}/releases/latest/download/discord-yt-music-bot-linux-arm64`
  : `https://github.com/${REPO}/releases/latest/download/discord-yt-music-bot-linux`;

const YTDLP_BASE = IS_ALPINE
  ? (IS_ARM64 ? "yt-dlp_musllinux_aarch64" : "yt-dlp_musllinux")
  : (IS_ARM64 ? "yt-dlp_linux_aarch64" : "yt-dlp_linux");
const YTDLP_ZIP_URL = `https://github.com/yt-dlp/yt-dlp/releases/latest/download/${YTDLP_BASE}.zip`;
const YTDLP_SINGLE_URL = `https://github.com/yt-dlp/yt-dlp/releases/latest/download/${YTDLP_BASE}`;

const FFMPEG_URL = IS_ARM64
  ? "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-linux-arm64"
  : "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-linux-x64";

const QJS_URL = IS_ARM64
  ? "https://github.com/quickjs-ng/quickjs/releases/latest/download/qjs-linux-aarch64"
  : "https://github.com/quickjs-ng/quickjs/releases/latest/download/qjs-linux-x86_64";

const RUN_ENV = {
  ...process.env,
  PATH: `${BIN_DIR}:${process.env.PATH || ""}`,
  TMPDIR: TMP_DIR,
  TEMP: TMP_DIR,
  TMP: TMP_DIR,
  XDG_CONFIG_HOME: path.join(__dirname, ".config"),
  NODE_OPTIONS: "--v8-pool-size=1 --max-old-space-size=128",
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
  if (!fs.existsSync(binPath)) return { ok: false, reason: "khong ton tai" };
  const res = spawnSync(binPath, args, { env: RUN_ENV, encoding: "utf8" });
  if (res.status === 0) {
    return { ok: true, out: (res.stdout || "").trim().split("\n")[0] };
  }
  const detail = res.error
    ? res.error.message
    : (res.stderr || res.stdout || `exit ${res.status}`).trim();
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
  const sizeMb = (fs.statSync(dest).size / (1024 * 1024)).toFixed(1);
  console.log(`[ENDHOST] Da tai xong ${label} (${sizeMb} MB).`);
}

async function installYtdlpOnedir() {
  const zipPath = path.join(TMP_DIR, `${YTDLP_BASE}.zip`);
  await downloadFile(YTDLP_ZIP_URL, zipPath, `${YTDLP_BASE}.zip (ban nhanh onedir)`);

  fs.rmSync(YTDLP_DIR, { recursive: true, force: true });
  fs.mkdirSync(YTDLP_DIR, { recursive: true });

  console.log("[ENDHOST] Dang giai nen yt-dlp onedir (chi giai nen 1 lan duy nhat)...");
  const unzip = spawnSync("unzip", ["-q", "-o", zipPath, "-d", YTDLP_DIR], {
    env: RUN_ENV,
    encoding: "utf8",
  });
  fs.rmSync(zipPath, { force: true });

  if (unzip.status !== 0) {
    throw new Error(`unzip that bai: ${(unzip.stderr || unzip.error?.message || "").trim()}`);
  }

  const candidates = [
    path.join(YTDLP_DIR, YTDLP_BASE),
    path.join(YTDLP_DIR, "yt-dlp"),
  ];
  let exePath = candidates.find((p) => fs.existsSync(p));
  if (!exePath) {
    for (const entry of fs.readdirSync(YTDLP_DIR)) {
      const full = path.join(YTDLP_DIR, entry);
      if (fs.statSync(full).isFile() && isValidElf(full)) {
        exePath = full;
        break;
      }
    }
  }
  if (!exePath) {
    throw new Error("Khong tim thay file thuc thi yt-dlp sau khi giai nen zip.");
  }

  fs.chmodSync(exePath, 0o755);
  fs.writeFileSync(YTDLP_BIN, `#!/bin/sh\nexec "${exePath}" "$@"\n`, "utf8");
  fs.chmodSync(YTDLP_BIN, 0o755);
  fs.writeFileSync(YTDLP_MARKER, "ok\n", "utf8");
}

function resolveNetscapeCookies() {
  if (!fs.existsSync(COOKIES_FILE) || fs.statSync(COOKIES_FILE).size <= 20) {
    return null;
  }
  const raw = fs.readFileSync(COOKIES_FILE, "utf8").trim();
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

function writeYtdlpConfig(useQuickJs) {
  fs.mkdirSync(CONFIG_DIR, { recursive: true });
  const cacheDir = path.join(TMP_DIR, "yt-dlp-cache");
  fs.mkdirSync(cacheDir, { recursive: true });

  const jsRuntimeLine = useQuickJs
    ? `--js-runtimes quickjs:${QJS_BIN}`
    : `--js-runtimes node:${process.execPath}`;

  console.log(
    `[ENDHOST] JS runtime cho yt-dlp: ${useQuickJs ? "QuickJS (sieu nhe CPU/RAM)" : "Node.js (du phong)"}`
  );

  const lines = [
    jsRuntimeLine,
    `--cache-dir ${cacheDir}`,
    "--no-update",
    "--no-check-certificates",
    "--socket-timeout 10",
    "--retries 2",
    "-S acodec:opus",
  ];

  const activeCookies = resolveNetscapeCookies();
  if (activeCookies) {
    lines.push(`--cookies ${activeCookies}`);
    console.log("[ENDHOST] Da kich hoat cookies.txt cho yt-dlp.");
  } else {
    console.log("[ENDHOST] Chua co cookies.txt — hay upload cookies.txt vao thu muc goc roi Restart neu YouTube yeu cau.");
  }

  fs.writeFileSync(path.join(CONFIG_DIR, "config"), lines.join("\n") + "\n", "utf8");
}

async function ensureBinaries() {
  fs.mkdirSync(BIN_DIR, { recursive: true });
  fs.mkdirSync(TMP_DIR, { recursive: true });
  const forceUpdate = process.env.AUTO_UPDATE === "1";

  if (forceUpdate || !isValidElf(BOT_BIN)) {
    await downloadFile(BOT_URL, BOT_BIN, `discord-yt-music-bot (Linux ${ARCH})`);
    fs.chmodSync(BOT_BIN, 0o755);
  }

  let ytdlpCheck = fs.existsSync(YTDLP_MARKER)
    ? testExec(YTDLP_BIN, ["--version"])
    : { ok: false, reason: "nang cap sang ban nhanh onedir" };

  if (!ytdlpCheck.ok) {
    console.log(`[ENDHOST] Dang cai dat yt-dlp onedir (${ytdlpCheck.reason})...`);
    try {
      await installYtdlpOnedir();
    } catch (err) {
      console.warn(`[ENDHOST] Khong dung duoc ban onedir (${err.message}), du phong ban 1 file...`);
      await downloadFile(YTDLP_SINGLE_URL, YTDLP_BIN, YTDLP_BASE);
      fs.chmodSync(YTDLP_BIN, 0o755);
    }
    ytdlpCheck = testExec(YTDLP_BIN, ["--version"]);
  }

  if (ytdlpCheck.ok) {
    console.log(`[ENDHOST] yt-dlp san sang: ${ytdlpCheck.out}`);
  } else {
    console.error(`[ENDHOST] Canh bao: yt-dlp van bao loi: ${ytdlpCheck.reason}`);
  }

  let ffmpegCheck = testExec(FFMPEG_BIN, ["-version"]);
  if (!ffmpegCheck.ok) {
    await downloadFile(FFMPEG_URL, FFMPEG_BIN, `ffmpeg (Linux ${ARCH})`);
    fs.chmodSync(FFMPEG_BIN, 0o755);
    ffmpegCheck = testExec(FFMPEG_BIN, ["-version"]);
  }
  if (ffmpegCheck.ok) {
    console.log(`[ENDHOST] ffmpeg san sang: ${ffmpegCheck.out}`);
  }

  // Tải QuickJS (~2.4 MB) làm JS runtime siêu nhẹ cho yt-dlp thay thế Node.js V8
  let qjsCheck = testExec(QJS_BIN, ["-e", "1"]);
  if (!qjsCheck.ok) {
    try {
      await downloadFile(QJS_URL, QJS_BIN, `QuickJS (Linux ${ARCH})`);
      fs.chmodSync(QJS_BIN, 0o755);
      qjsCheck = testExec(QJS_BIN, ["-e", "1"]);
    } catch (err) {
      console.warn(`[ENDHOST] Khong tai duoc QuickJS (${err.message}), dung Node.js du phong.`);
    }
  }
  if (qjsCheck.ok) {
    console.log("[ENDHOST] QuickJS san sang (tiet kiem toi da CPU/RAM khi giai ma YouTube).");
  }

  return qjsCheck.ok;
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

  const useQuickJs = await ensureBinaries();
  writeYtdlpConfig(useQuickJs);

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
