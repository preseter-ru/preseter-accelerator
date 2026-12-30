import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ENGINE_DIR = path.resolve(__dirname, "..");
const ASSETS_DIR = path.join(ENGINE_DIR, "assets");
const TEMPLATE_PATH = path.join(ENGINE_DIR, "msix", "AppxManifest.template.xml");
const DIST_DIR = path.join(ENGINE_DIR, "dist");
const RELEASE_DIR = path.join(ENGINE_DIR, "target", "release");

function findMakeAppx() {
  const kitsRoot = path.join(
    process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)",
    "Windows Kits",
    "10",
    "bin"
  );
  if (fs.existsSync(kitsRoot)) {
    const versions = fs
      .readdirSync(kitsRoot)
      .filter((name) => /^\d+\.\d+\.\d+\.\d+$/.test(name))
      .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }));
    for (const ver of versions) {
      const candidate = path.join(kitsRoot, ver, "x64", "makeappx.exe");
      if (fs.existsSync(candidate)) return candidate;
    }
  }
  throw new Error(
    "makeappx.exe не найден в Windows Kits 10. Установите Windows 10/11 SDK."
  );
}

function generateMsixAssets(srcPng, outAssetsDir) {
  fs.mkdirSync(outAssetsDir, { recursive: true });
  const psScript = `
    Add-Type -AssemblyName System.Drawing
    $src = [System.Drawing.Image]::FromFile('${srcPng.replace(/'/g, "''")}')
    try {
      function Save-CenteredIcon([int]$w, [int]$h, [int]$iconSize, [string]$fileName) {
        $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $g.Clear([System.Drawing.Color]::Transparent)
        $x = [int](($w - $iconSize) / 2)
        $y = [int](($h - $iconSize) / 2)
        $g.DrawImage($src, $x, $y, $iconSize, $iconSize)
        $g.Dispose()
        $bmp.Save((Join-Path '${outAssetsDir.replace(/'/g, "''")}' $fileName), [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
      }
      Save-CenteredIcon 50 50 44 "StoreLogo.png"
      Save-CenteredIcon 44 44 38 "Square44x44Logo.png"
      Save-CenteredIcon 150 150 100 "Square150x150Logo.png"
      Save-CenteredIcon 310 150 100 "Wide310x150Logo.png"
    } finally {
      $src.Dispose()
    }
  `;
  execFileSync("powershell", ["-NoProfile", "-Command", psScript], {
    stdio: "inherit",
  });
}

function main() {
  const cargoToml = fs.readFileSync(path.join(ENGINE_DIR, "Cargo.toml"), "utf8");
  const versionMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
  const appVersion = versionMatch?.[1];
  if (!appVersion || !/^\d+\.\d+\.\d+$/.test(appVersion)) {
    throw new Error(`Unexpected Cargo.toml version: ${appVersion}`);
  }
  const msixVersion = `${appVersion}.0`;

  if (!process.argv.includes("--skip-cargo-build")) {
    execFileSync(process.execPath, [path.join(__dirname, "build-installer.mjs"), "--ico-only"], {
      cwd: ENGINE_DIR,
      stdio: "inherit",
    });
    const cargoBin = path.join(process.env.USERPROFILE || "", ".cargo", "bin", "cargo.exe");
    const cargoCmd = fs.existsSync(cargoBin) ? cargoBin : "cargo";
    console.log("Building preseter-accelerator (release)...");
    execFileSync(cargoCmd, ["build", "--release", "--locked"], {
      cwd: ENGINE_DIR,
      stdio: "inherit",
    });
  }

  const exePath = path.join(RELEASE_DIR, "preseter-accelerator.exe");
  const dmlPath = path.join(RELEASE_DIR, "DirectML.dll");
  const srcIcon = path.join(ASSETS_DIR, "icon-512.png");
  for (const req of [exePath, dmlPath, srcIcon, TEMPLATE_PATH]) {
    if (!fs.existsSync(req)) {
      throw new Error(`Required file not found: ${req}`);
    }
  }

  const makeAppx = findMakeAppx();
  fs.mkdirSync(DIST_DIR, { recursive: true });
  const outMsix = path.join(DIST_DIR, `PreseterAccelerator-${appVersion}-x64.msix`);
  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), "preseter-msix-"));

  try {
    fs.copyFileSync(exePath, path.join(stageDir, "preseter-accelerator.exe"));
    fs.copyFileSync(dmlPath, path.join(stageDir, "DirectML.dll"));

    const manifest = fs
      .readFileSync(TEMPLATE_PATH, "utf8")
      .replaceAll("{{MSIX_VERSION}}", msixVersion);
    fs.writeFileSync(path.join(stageDir, "AppxManifest.xml"), manifest, "utf8");

    generateMsixAssets(srcIcon, path.join(stageDir, "Assets"));

    console.log(`Packing MSIX v${msixVersion} via MakeAppx...`);
    execFileSync(makeAppx, ["pack", "/v", "/o", "/d", stageDir, "/p", outMsix], {
      stdio: "inherit",
    });
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }

  const stat = fs.statSync(outMsix);
  const sha = createHash("sha256").update(fs.readFileSync(outMsix)).digest("hex");
  console.log(`\nMSIX package ready (for Microsoft Partner Center): ${outMsix}`);
  console.log(`Version: ${msixVersion}`);
  console.log(`Size: ${(stat.size / (1024 * 1024)).toFixed(2)} MB`);
  console.log(`SHA-256: ${sha}`);
}

main();
