import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ENGINE_DIR = path.resolve(__dirname, "..");
const REPO_ROOT = path.resolve(ENGINE_DIR, "../..");
const ASSETS_DIR = path.join(ENGINE_DIR, "assets");
const INSTALLER_DIR = path.join(ENGINE_DIR, "installer");
const ISS_PATH = path.join(INSTALLER_DIR, "preseter-accelerator.iss");
const ICO_PATH = path.join(INSTALLER_DIR, "preseter-logo.ico");
const MONOREPO_DOWNLOADS_DIR = path.join(REPO_ROOT, "apps/site/public/downloads");
const IS_STANDALONE =
  process.argv.includes("--standalone") ||
  !fs.existsSync(path.join(REPO_ROOT, "apps/site"));
const ICO_ONLY = process.argv.includes("--ico-only");
const OUT_DIR = IS_STANDALONE
  ? path.join(ENGINE_DIR, "dist")
  : MONOREPO_DOWNLOADS_DIR;
const OUT_EXE = path.join(OUT_DIR, "PreseterAcceleratorSetup.exe");

function getExplicitNotes(argv) {
  const notes = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--note" && argv[i + 1]) {
      notes.push(argv[i + 1].trim());
      i++;
    } else if (argv[i] === "--notes" && argv[i + 1]) {
      const raw = argv[i + 1].trim();
      if (raw.startsWith("[")) {
        const parsed = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          notes.push(...parsed.map((s) => String(s).trim()).filter(Boolean));
        }
      } else {
        notes.push(...raw.split(/\r?\n|\|/).map((s) => s.trim()).filter(Boolean));
      }
      i++;
    }
  }
  return notes.filter(Boolean);
}

/**
 * Generates a standards-compliant Windows .ico (16, 32, 48, 256 px PNG-in-ICO)
 * directly from the official Preseter 512px brand icon.
 */
function buildIcoFromBrandPngs(filePath) {
  const src192 = path.join(REPO_ROOT, "apps/web/public/icons/icon-192.png");
  const src512 = path.join(REPO_ROOT, "apps/web/public/icons/icon-512.png");
  const asset192 = path.join(ASSETS_DIR, "icon-192.png");
  const asset512 = path.join(ASSETS_DIR, "icon-512.png");

  fs.mkdirSync(ASSETS_DIR, { recursive: true });
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  if (fs.existsSync(src192)) fs.copyFileSync(src192, asset192);
  if (fs.existsSync(src512)) fs.copyFileSync(src512, asset512);
  if (!fs.existsSync(asset512)) {
    throw new Error(`Brand icon source not found: ${asset512}`);
  }

  const sizes = [16, 32, 48, 256];
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "preseter-ico-"));
  try {
    const psScript = `
      Add-Type -AssemblyName System.Drawing
      $src = [System.Drawing.Image]::FromFile('${asset512.replace(/'/g, "''")}')
      try {
        foreach ($s in 16,32,48,256) {
          $bmp = New-Object System.Drawing.Bitmap($s, $s, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
          $g = [System.Drawing.Graphics]::FromImage($bmp)
          $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
          $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
          $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
          $g.Clear([System.Drawing.Color]::Transparent)
          $g.DrawImage($src, 0, 0, $s, $s)
          $g.Dispose()
          $bmp.Save((Join-Path '${tmpDir.replace(/'/g, "''")}' ("icon_" + $s + ".png")), [System.Drawing.Imaging.ImageFormat]::Png)
          $bmp.Dispose()
        }
      } finally {
        $src.Dispose()
      }
    `;
    execFileSync("powershell", ["-NoProfile", "-Command", psScript], {
      stdio: "inherit",
    });

    const entries = sizes.map((size) => ({
      size,
      data: fs.readFileSync(path.join(tmpDir, `icon_${size}.png`)),
    }));

    const header = Buffer.alloc(6);
    header.writeUInt16LE(0, 0);
    header.writeUInt16LE(1, 2); // ICO
    header.writeUInt16LE(entries.length, 4);

    const dirEntries = [];
    let offset = 6 + entries.length * 16;
    for (const item of entries) {
      const entry = Buffer.alloc(16);
      entry[0] = item.size >= 256 ? 0 : item.size;
      entry[1] = item.size >= 256 ? 0 : item.size;
      entry[2] = 0;
      entry[3] = 0;
      entry.writeUInt16LE(1, 4);
      entry.writeUInt16LE(32, 6);
      entry.writeUInt32LE(item.data.length, 8);
      entry.writeUInt32LE(offset, 12);
      dirEntries.push(entry);
      offset += item.data.length;
    }

    fs.writeFileSync(
      filePath,
      Buffer.concat([header, ...dirEntries, ...entries.map((e) => e.data)])
    );
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function findIscc() {
  const candidates = [
    path.join(process.env["ProgramFiles(x86)"] || "", "Inno Setup 6", "ISCC.exe"),
    path.join(process.env.ProgramFiles || "", "Inno Setup 6", "ISCC.exe"),
    path.join(process.env.LOCALAPPDATA || "", "Programs", "Inno Setup 6", "ISCC.exe"),
  ];
  for (const p of candidates) {
    if (p && fs.existsSync(p)) return p;
  }
  throw new Error(
    "Inno Setup Compiler (ISCC.exe) не найден. Установите: winget install JRSoftware.InnoSetup"
  );
}

function main() {
  buildIcoFromBrandPngs(ICO_PATH);
  console.log("Generated multi-size .ico (16/32/48/256) from official Preseter icon:", ICO_PATH);

  if (ICO_ONLY) {
    return;
  }

  fs.mkdirSync(OUT_DIR, { recursive: true });

  const cargoToml = fs.readFileSync(path.join(ENGINE_DIR, "Cargo.toml"), "utf8");
  const versionMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
  const appVersion = versionMatch?.[1] ?? "0.1.0";

  if (!process.argv.includes("--skip-cargo-build")) {
    const cargoBin = path.join(process.env.USERPROFILE || "", ".cargo", "bin", "cargo.exe");
    const cargoCmd = fs.existsSync(cargoBin) ? cargoBin : "cargo";
    console.log("Building preseter-accelerator (release)...");
    execFileSync(cargoCmd, ["build", "--release", "--locked"], {
      cwd: ENGINE_DIR,
      stdio: "inherit",
    });
  } else {
    console.log("Skipping cargo build (--skip-cargo-build): using existing target/release/preseter-accelerator.exe");
  }

  const iscc = findIscc();
  console.log(`Compiling Windows installer v${appVersion} via Inno Setup (${IS_STANDALONE ? "standalone" : "monorepo"} mode)...`);
  execFileSync(iscc, [`/DMyOutputDir=${OUT_DIR}`, `/DMyAppVersion=${appVersion}`, ISS_PATH], {
    cwd: INSTALLER_DIR,
    stdio: "inherit",
  });

  const stat = fs.statSync(OUT_EXE);
  const sha = createHash("sha256").update(fs.readFileSync(OUT_EXE)).digest("hex");

  if (IS_STANDALONE) {
    const sumsPath = path.join(OUT_DIR, "SHA256SUMS.txt");
    fs.writeFileSync(sumsPath, `${sha}  PreseterAcceleratorSetup.exe\n`, "utf8");
    console.log(`\nInstaller ready: ${OUT_EXE}`);
    console.log(`Version: v${appVersion}`);
    console.log(`Checksums written: ${sumsPath}`);
    console.log(`Size: ${(stat.size / (1024 * 1024)).toFixed(2)} MB`);
    console.log(`SHA-256: ${sha}`);
  } else {
    const latestManifestPath = path.join(OUT_DIR, "preseter-accelerator-latest.json");
    const explicitNotes = getExplicitNotes(process.argv);
    let prevNotes = [];
    if (fs.existsSync(latestManifestPath)) {
      try {
        const prev = JSON.parse(fs.readFileSync(latestManifestPath, "utf8"));
        const prevVersion = typeof prev.version === "string" ? prev.version : null;
        if (prevVersion === appVersion && Array.isArray(prev.notes)) {
          prevNotes = prev.notes;
        }
      } catch {
        // ignore
      }
    }
    const defaultNotes = [
      `Релиз Preseter Accelerator ${appVersion} (Ускоритель Пресетер)`,
      "Компактное нативное окно статуса в фирменной светлой теме Пресетер с поддержкой HiDPI",
      "Проверка обновлений прямо в окне без лишнего открытия браузера, сворачивание в трей по крестику",
      "DirectML (NVIDIA / AMD / Intel) и CPU, автовыгрузка воркера за 15 секунд (~1–2 МБ ОЗУ в простое)",
    ];
    const latestManifest = {
      version: appVersion,
      minVersion: "1.0.0",
      publishedAt: new Date().toISOString(),
      downloadUrl: "/downloads/PreseterAcceleratorSetup.exe",
      sha256: sha,
      sizeBytes: stat.size,
      notes:
        explicitNotes.length > 0
          ? explicitNotes
          : prevNotes.length > 0
            ? prevNotes
            : defaultNotes,
    };
    fs.writeFileSync(latestManifestPath, `${JSON.stringify(latestManifest, null, 2)}\n`, "utf8");
    console.log(`\nInstaller ready: ${OUT_EXE}`);
    console.log(`Version: v${appVersion}`);
    console.log(`Manifest updated: ${latestManifestPath}`);
    console.log(`Size: ${(stat.size / (1024 * 1024)).toFixed(2)} MB`);
    console.log(`SHA-256: ${sha}`);
  }

  if (process.argv.includes("--to-downloads")) {
    const downloadsDir = path.join(os.homedir(), "Downloads");
    if (fs.existsSync(downloadsDir)) {
      const target = path.join(downloadsDir, "PreseterAcceleratorSetup.exe");
      fs.copyFileSync(OUT_EXE, target);
      console.log(`Copied installer to Downloads: ${target}`);
    }
  }
}

main();
