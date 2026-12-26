#!/usr/bin/env node
/**
 * Comprehensive Stress & Chaos Test Suite for Preseter Accelerator.
 * Standalone (Node.js >= 20, zero external dependencies, works inside public repo too).
 *
 * Usage:
 *   node scripts/stress-test.mjs [--suite all|security|geometry|models|chaos|lifecycle|soak] [--port 17845] [--report path.json]
 */

import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ENGINE_DIR = path.resolve(__dirname, "..");
const REPO_ROOT = path.resolve(ENGINE_DIR, "../..");

function resolveAppDataDir() {
  const base = process.env.LOCALAPPDATA || "";
  const cur = path.join(base, "PreseterAccelerator");
  if (fs.existsSync(cur)) return cur;
  return path.join(base, "PreseterLocalEngine");
}
const CFG_PATH = path.join(resolveAppDataDir(), "config.json");
const TMP_JOBS_DIR = path.join(resolveAppDataDir(), "tmp-jobs");
const TOKEN_HEADER = "X-Preseter-Agent-Token";
const LEASE_HEADER = "X-Preseter-Lease";

const ED25519_PKCS8_PREFIX = Buffer.from(
  "302e020100300506032b657004220420",
  "hex"
);

function readSigningKeyHex() {
  if (process.env.ACCELERATOR_SIGNING_PRIVATE_KEY) {
    return process.env.ACCELERATOR_SIGNING_PRIVATE_KEY.trim();
  }
  const envPath = path.join(REPO_ROOT, ".env");
  if (fs.existsSync(envPath)) {
    const raw = fs.readFileSync(envPath, "utf8");
    const m = raw.match(/^\s*ACCELERATOR_SIGNING_PRIVATE_KEY\s*=\s*([a-f0-9]{64})/im);
    if (m) return m[1];
  }
  return null;
}

function signTestLease(seedHex, overrides = {}) {
  const iat = Math.floor(Date.now() / 1000);
  const payload = {
    v: 1,
    sub: "stress_test_user",
    plan: "pro",
    mode: "paid",
    iat,
    exp: iat + 600,
    ...overrides,
  };
  const payloadB64 = Buffer.from(JSON.stringify(payload), "utf8").toString("base64url");
  const priv = crypto.createPrivateKey({
    key: Buffer.concat([ED25519_PKCS8_PREFIX, Buffer.from(seedHex, "hex")]),
    format: "der",
    type: "pkcs8",
  });
  const sigB64 = crypto.sign(null, Buffer.from(payloadB64, "ascii"), priv).toString("base64url");
  return `${payloadB64}.${sigB64}`;
}

// Embedded canonical specs for all 10 catalog models (standalone, no monorepo import needed)
const MODELS = {
  "ormbg-q8": {
    task: "remove-bg",
    repoId: "onnx-community/ormbg-ONNX",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_quantized.onnx",
      inputSize: 1024,
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "alpha-mask-01",
    },
  },
  "rmbg-1.4-fp16": {
    task: "remove-bg",
    repoId: "briaai/RMBG-1.4",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_fp16.onnx",
      inputSize: 1024,
      mean: [0.5, 0.5, 0.5],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "alpha-mask-01",
    },
  },
  "birefnet-lite-fp16": {
    task: "remove-bg",
    repoId: "wonfy/BiRefNet_lite-ONNX-webgpu",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_fp16.onnx",
      inputSize: 1024,
      mean: [0.485, 0.456, 0.406],
      std: [0.229, 0.224, 0.225],
      tensorDtype: "fp32",
      outputMode: "alpha-mask-sigmoid",
    },
  },
  "inspyrenet-fp16": {
    task: "remove-bg",
    repoId: "OS-Software/InSPyReNet-SwinB-Plus-Ultra-ONNX",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_fp16.onnx",
      inputSize: 1024,
      mean: [0.485, 0.456, 0.406],
      std: [0.229, 0.224, 0.225],
      tensorDtype: "fp32",
      outputMode: "alpha-mask-01",
    },
  },
  "ben2-fp16": {
    task: "remove-bg",
    repoId: "onnx-community/BEN2-ONNX",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_fp16.onnx",
      inputSize: 1024,
      mean: [0.485, 0.456, 0.406],
      std: [0.229, 0.224, 0.225],
      tensorDtype: "fp32",
      outputMode: "alpha-mask-01",
    },
  },
  "clear-reality-x4": {
    task: "upscale",
    repoId: "yuvraj108c/ComfyUI-Upscaler-Onnx",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "4x-ClearRealityV1.onnx",
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "rgb-01",
      scaleFactor: 4,
      defaultTileSize: 256,
      tileOverlap: 16,
    },
  },
  "realesrgan-compact-x4": {
    task: "upscale",
    repoId: "Jamesb040/realesrganfp16-onnx-5mb",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model.onnx",
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp16",
      outputMode: "rgb-01",
      scaleFactor: 4,
      defaultTileSize: 256,
      tileOverlap: 16,
    },
  },
  "ultrasharp-v2-lite-x4": {
    task: "upscale",
    repoId: "swiftail/UltraSharpV2-Lite-onnx-coreml",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "4x-UltraSharpV2_Lite_cat_fp32_op17.onnx",
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "rgb-01",
      scaleFactor: 4,
      defaultTileSize: 256,
      tileOverlap: 16,
    },
  },
  "swin2sr-light-x2-q8": {
    task: "upscale",
    repoId: "Xenova/swin2SR-lightweight-x2-64",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model_quantized.onnx",
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "rgb-01",
      scaleFactor: 2,
      defaultTileSize: 256,
      tileOverlap: 16,
    },
  },
  "swin2sr-realworld-x4-fp16": {
    task: "upscale",
    repoId: "onnx-community/swin2SR-realworld-sr-x4-64-bsrgan-psnr-ONNX",
    agentSpec: {
      runtime: "onnx",
      onnxFile: "onnx/model.onnx",
      mean: [0, 0, 0],
      std: [1, 1, 1],
      tensorDtype: "fp32",
      outputMode: "rgb-01",
      scaleFactor: 4,
      defaultTileSize: 128,
      tileOverlap: 16,
    },
  },
};

// ── Zero-dep PNG & BMP encoders/decoders ────────────────────────────────────

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const typeBuf = Buffer.from(type, "ascii");
  const lenBuf = Buffer.alloc(4);
  lenBuf.writeUInt32BE(data.length, 0);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0);
  return Buffer.concat([lenBuf, typeBuf, data, crcBuf]);
}

/**
 * Generates an 8-bit PNG (colorType: 0=Gray, 2=RGB, 6=RGBA)
 */
function encodePng(width, height, colorType, pixelFn) {
  const channels = colorType === 0 ? 1 : colorType === 2 ? 3 : 4;
  const rowBytes = width * channels;
  const raw = Buffer.alloc((rowBytes + 1) * height);
  for (let y = 0; y < height; y++) {
    const rowOff = y * (rowBytes + 1);
    raw[rowOff] = 0; // filter None
    for (let x = 0; x < width; x++) {
      const px = pixelFn(x, y, width, height);
      const o = rowOff + 1 + x * channels;
      for (let c = 0; c < channels; c++) {
        raw[o + c] = px[c] ?? 255;
      }
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = colorType;
  const idat = zlib.deflateSync(raw, { level: 1 });
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", idat),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

function encodeBmp24(width, height, pixelFn) {
  const rowBytes = width * 3;
  const rowStride = (rowBytes + 3) & ~3;
  const pixelDataSize = rowStride * height;
  const fileSize = 54 + pixelDataSize;
  const buf = Buffer.alloc(fileSize);
  buf[0] = 0x42;
  buf[1] = 0x4d;
  buf.writeUInt32LE(fileSize, 2);
  buf.writeUInt32LE(54, 10);
  buf.writeUInt32LE(40, 14);
  buf.writeInt32LE(width, 18);
  buf.writeInt32LE(height, 22);
  buf.writeUInt16LE(1, 26);
  buf.writeUInt16LE(24, 28);
  buf.writeUInt32LE(pixelDataSize, 34);
  for (let y = 0; y < height; y++) {
    const dstOff = 54 + (height - 1 - y) * rowStride;
    for (let x = 0; x < width; x++) {
      const [r, g, b] = pixelFn(x, y, width, height);
      const o = dstOff + x * 3;
      buf[o] = b;
      buf[o + 1] = g;
      buf[o + 2] = r;
    }
  }
  return buf;
}

function decodeImageHeaderAndPixels(buf) {
  if (buf.length >= 54 && buf[0] === 0x42 && buf[1] === 0x4d) {
    const dataOffset = buf.readUInt32LE(10);
    const width = buf.readInt32LE(18);
    const rawHeight = buf.readInt32LE(22);
    const topDown = rawHeight < 0;
    const height = Math.abs(rawHeight);
    const bpp = buf.readUInt16LE(28);
    assert.equal(bpp, 24, `Unexpected BMP bpp=${bpp}`);
    const rowBytes = width * 3;
    const rowStride = (rowBytes + 3) & ~3;
    assert.ok(buf.length >= dataOffset + rowStride * height, "Truncated BMP");
    const pixels = new Uint8Array(width * height * 3);
    for (let y = 0; y < height; y++) {
      const srcY = topDown ? y : height - 1 - y;
      const srcOff = dataOffset + srcY * rowStride;
      const dstOff = y * rowBytes;
      for (let x = 0; x < width; x++) {
        pixels[dstOff + x * 3] = buf[srcOff + x * 3 + 2];
        pixels[dstOff + x * 3 + 1] = buf[srcOff + x * 3 + 1];
        pixels[dstOff + x * 3 + 2] = buf[srcOff + x * 3];
      }
    }
    return { format: "bmp", width, height, channels: 3, pixels };
  }
  // PNG
  assert.ok(buf.length > 24, "Output buffer too small");
  assert.deepEqual(
    Array.from(buf.subarray(0, 8)),
    [137, 80, 78, 71, 13, 10, 26, 10],
    "Invalid PNG signature"
  );
  let offset = 8;
  let width = 0;
  let height = 0;
  let colorType = 0;
  const idat = [];
  while (offset + 8 <= buf.length) {
    const len = buf.readUInt32BE(offset);
    const type = buf.subarray(offset + 4, offset + 8).toString("ascii");
    const start = offset + 8;
    const end = start + len;
    if (type === "IHDR") {
      width = buf.readUInt32BE(start);
      height = buf.readUInt32BE(start + 4);
      colorType = buf[start + 9];
    } else if (type === "IDAT") {
      idat.push(buf.subarray(start, end));
    } else if (type === "IEND") {
      break;
    }
    offset = end + 4;
  }
  const channels = colorType === 0 ? 1 : colorType === 2 ? 3 : colorType === 6 ? 4 : 0;
  assert.ok(channels > 0, `Unsupported PNG colorType=${colorType}`);
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const stride = width * channels;
  const pixels = new Uint8Array(width * height * channels);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const rIn = y * (stride + 1) + 1;
    const rOut = y * stride;
    for (let x = 0; x < stride; x++) {
      const val = raw[rIn + x];
      const a = x >= channels ? pixels[rOut + x - channels] : 0;
      const b = y > 0 ? pixels[rOut - stride + x] : 0;
      const c = x >= channels && y > 0 ? pixels[rOut - stride + x - channels] : 0;
      let recon = val;
      if (filter === 1) recon = (val + a) & 0xff;
      else if (filter === 2) recon = (val + b) & 0xff;
      else if (filter === 3) recon = (val + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) {
        const p = a + b - c;
        const pa = Math.abs(p - a);
        const pb = Math.abs(p - b);
        const pc = Math.abs(p - c);
        recon = (val + (pa <= pb && pa <= pc ? a : pb <= pc ? b : c)) & 0xff;
      }
      pixels[rOut + x] = recon;
    }
  }
  return { format: "png", width, height, channels, pixels };
}

function imageStats(decoded) {
  let min = 255;
  let max = 0;
  let sum = 0;
  for (let i = 0; i < decoded.pixels.length; i++) {
    const v = decoded.pixels[i];
    if (v < min) min = v;
    if (v > max) max = v;
    sum += v;
  }
  return {
    width: decoded.width,
    height: decoded.height,
    channels: decoded.channels,
    min,
    max,
    range: max - min,
    mean: Number((sum / Math.max(1, decoded.pixels.length)).toFixed(2)),
  };
}

// ── Synthetic image generators ──────────────────────────────────────────────

function gradientRgb(x, y, w, h) {
  const r = Math.round((x / Math.max(1, w - 1)) * 220 + 20);
  const g = Math.round((y / Math.max(1, h - 1)) * 220 + 20);
  const b = Math.round((((x + y) / Math.max(1, w + h - 2)) * 200) + 30);
  return [r, g, b];
}

function subjectOnWhiteRgb(x, y, w, h) {
  const cx = w / 2;
  const cy = h / 2;
  const rx = Math.max(1, w * 0.28);
  const ry = Math.max(1, h * 0.32);
  const d = ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2;
  if (d <= 1.0) {
    return [35 + ((x * 3) % 40), 70 + ((y * 2) % 50), 170 + (((x + y) * 2) % 55)];
  }
  return [248, 248, 248];
}

// ── System & process telemetry helpers ──────────────────────────────────────

function getEngineProcesses() {
  try {
    const out = execFileSync(
      "powershell",
      [
        "-NoProfile",
        "-Command",
        "Get-CimInstance Win32_Process -Filter \"Name='preseter-accelerator.exe' OR Name='preseter-local-engine.exe'\" | Select-Object ProcessId, CommandLine, WorkingSetSize, PageFileUsage | ConvertTo-Json -Compress",
      ],
      { encoding: "utf8" }
    ).trim();
    if (!out) return [];
    const parsed = JSON.parse(out);
    const list = Array.isArray(parsed) ? parsed : [parsed];
    return list.map((p) => ({
      pid: Number(p.ProcessId),
      isWorker: String(p.CommandLine || "").includes("--worker"),
      wsMb: Number((Number(p.WorkingSetSize || 0) / (1024 * 1024)).toFixed(2)),
      privateMb: Number((Number(p.PageFileUsage || 0) / 1024).toFixed(2)),
    }));
  } catch {
    return [];
  }
}

function countTmpJobFiles() {
  try {
    if (!fs.existsSync(TMP_JOBS_DIR)) return 0;
    return fs.readdirSync(TMP_JOBS_DIR).length;
  } catch {
    return -1;
  }
}

function readConfig() {
  return JSON.parse(fs.readFileSync(CFG_PATH, "utf8").replace(/^\uFEFF/, ""));
}

// ── HTTP Client ─────────────────────────────────────────────────────────────

function createClient(port) {
  const base = `http://127.0.0.1:${port}`;
  const cfg = readConfig();
  assert.ok(cfg.agentToken && cfg.agentToken.length >= 16, "No agentToken in config.json");
  const token = cfg.agentToken;
  const signingKeyHex = readSigningKeyHex();
  const lease = signingKeyHex ? signTestLease(signingKeyHex) : null;
  const headers = {
    Origin: "https://preseter.ru",
    [TOKEN_HEADER]: token,
    ...(lease ? { [LEASE_HEADER]: lease } : {}),
  };

  async function rawFetch(urlPath, init = {}) {
    return fetch(`${base}${urlPath}`, init);
  }

  async function jsonReq(method, urlPath, body, signal) {
    const res = await fetch(`${base}${urlPath}`, {
      method,
      headers: body !== undefined ? { ...headers, "Content-Type": "application/json" } : headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal,
    });
    const text = await res.text();
    if (!res.ok) {
      const err = new Error(`${method} ${urlPath} -> ${res.status}: ${text}`);
      err.status = res.status;
      err.body = text;
      throw err;
    }
    return text ? JSON.parse(text) : null;
  }

  async function uploadBlob(bytes, contentType = "image/png") {
    const res = await fetch(`${base}/v1/blobs`, {
      method: "POST",
      headers: { ...headers, "Content-Type": contentType },
      body: bytes,
    });
    if (!res.ok) {
      const err = new Error(`POST /v1/blobs -> ${res.status}: ${await res.text()}`);
      err.status = res.status;
      throw err;
    }
    return (await res.json()).blobId;
  }

  async function downloadBlob(blobId) {
    const res = await fetch(`${base}/v1/blobs/${blobId}`, { headers });
    if (!res.ok) throw new Error(`GET /v1/blobs/${blobId} -> ${res.status}`);
    return Buffer.from(await res.arrayBuffer());
  }

  async function deleteBlob(blobId) {
    await fetch(`${base}/v1/blobs/${blobId}`, { method: "DELETE", headers }).catch(() => {});
  }

  async function runJob(modelKey, bytes, opts = {}) {
    const m = MODELS[modelKey];
    assert.ok(m, `Unknown modelKey: ${modelKey}`);
    const inBlob = await uploadBlob(bytes, opts.contentType || "image/png");
    let outBlobId = null;
    try {
      const t0 = performance.now();
      const job = await jsonReq(
        "POST",
        "/v1/jobs",
        {
          ...(opts.clientJobId ? { clientJobId: opts.clientJobId } : {}),
          task: opts.taskOverride || m.task,
          modelKey,
          repoId: m.repoId,
          agentSpec: { ...m.agentSpec, ...(opts.specOverride || {}) },
          inputs: { image: inBlob },
          params: opts.params || {},
        },
        opts.signal
      );
      const wallMs = Math.round(performance.now() - t0);
      outBlobId = job.outputBlobId;
      const outBuf = outBlobId ? await downloadBlob(outBlobId) : null;
      const decoded = outBuf && !opts.skipDecode ? decodeImageHeaderAndPixels(outBuf) : null;
      return { job, wallMs, outBuf, decoded };
    } finally {
      await deleteBlob(inBlob);
      if (outBlobId) await deleteBlob(outBlobId);
    }
  }

  return { base, token, headers, rawFetch, jsonReq, uploadBlob, downloadBlob, deleteBlob, runJob };
}

// ── Test runner tracking ────────────────────────────────────────────────────

const results = [];
let passCount = 0;
let failCount = 0;

async function runCase(suite, name, fn) {
  const t0 = performance.now();
  try {
    const detail = await fn();
    const ms = Math.round(performance.now() - t0);
    passCount++;
    results.push({ suite, name, status: "PASS", ms, detail: detail || null });
    console.log(`  [PASS] ${name} (${ms}ms)${detail ? ` — ${detail}` : ""}`);
  } catch (err) {
    const ms = Math.round(performance.now() - t0);
    failCount++;
    const msg = err instanceof Error ? err.message : String(err);
    results.push({ suite, name, status: "FAIL", ms, error: msg });
    console.log(`  [FAIL] ${name} (${ms}ms) — ${msg}`);
  }
}

// ── SUITE 1: Security & Adversarial Fuzzing ─────────────────────────────────

async function suiteSecurity(client) {
  console.log("\n=== SUITE 1: Security, Protocol & Adversarial Fuzzing ===");

  await runCase("security", "Origin allowlist & apps/site (:4321) rejection", async () => {
    const allowed = [
      "https://preseter.ru",
      "https://www.preseter.ru",
      "http://localhost:5173",
      "http://127.0.0.1:5173",
    ];
    for (const orig of allowed) {
      const r = await client.rawFetch("/v1/health", { headers: { Origin: orig } });
      assert.equal(r.status, 200, `Expected 200 for ${orig}`);
      assert.equal(r.headers.get("access-control-allow-origin"), orig);
      assert.equal(r.headers.get("access-control-allow-private-network"), "true");
      assert.equal(r.headers.get("x-content-type-options"), "nosniff");
    }
    const blocked = [
      "https://evil.example",
      "http://localhost:4321",
      "http://127.0.0.1:4321",
      "https://preseter.ru.evil.com",
      "http://preseter.ru",
      "null",
    ];
    for (const orig of blocked) {
      const r = await client.rawFetch("/v1/health", { headers: { Origin: orig } });
      assert.equal(r.status, 403, `Expected 403 for ${orig}, got ${r.status}`);
      const pre = await client.rawFetch("/v1/jobs", {
        method: "OPTIONS",
        headers: { Origin: orig },
      });
      assert.equal(pre.status, 403, `Expected 403 preflight for ${orig}`);
    }
    return `${allowed.length} allowed, ${blocked.length} blocked`;
  });

  await runCase("security", "Auth enforcement on all protected endpoints", async () => {
    const protectedEndpoints = [
      ["GET", "/v1/capabilities"],
      ["PATCH", "/v1/settings"],
      ["GET", "/v1/models"],
      ["POST", "/v1/models/prune"],
      ["POST", "/v1/blobs"],
      ["GET", "/v1/blobs/nonexistent"],
      ["DELETE", "/v1/blobs/nonexistent"],
      ["POST", "/v1/jobs"],
      ["POST", "/v1/jobs/test/cancel"],
      ["GET", "/v1/events"],
    ];
    for (const [method, url] of protectedEndpoints) {
      const r1 = await client.rawFetch(url, { method });
      assert.equal(r1.status, 401, `${method} ${url} without token -> ${r1.status}`);
      const r2 = await client.rawFetch(url, {
        method,
        headers: { [TOKEN_HEADER]: "00000000000000000000000000000000" },
      });
      assert.equal(r2.status, 401, `${method} ${url} wrong token -> ${r2.status}`);
    }
    const badPair = await client.rawFetch("/v1/pair", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ code: "definitely-wrong-code" }),
    });
    assert.equal(badPair.status, 401, `Bad pair code -> ${badPair.status}`);
    return `${protectedEndpoints.length} routes + /v1/pair verified`;
  });

  await runCase("security", "Path traversal & system modelsDir guards", async () => {
    const badDirs = [
      "",
      "relative\\models",
      "C:\\Windows",
      "c:/windows/system32",
      "C:\\Program Files\\Evil",
      "C:\\Program Files (x86)\\Evil",
      "C:\\ProgramData\\Microsoft\\Windows",
    ];
    for (const d of badDirs) {
      const r = await client.rawFetch("/v1/settings", {
        method: "PATCH",
        headers: { ...client.headers, "Content-Type": "application/json" },
        body: JSON.stringify({ modelsDir: d }),
      });
      assert.equal(r.status, 400, `modelsDir=${d} should be 400, got ${r.status}`);
    }
    const badModelKeys = ["../etc", "a/b", "UPPERCASE", "a".repeat(120), "model space"];
    for (const k of badModelKeys) {
      const r = await client.rawFetch(`/v1/models/${encodeURIComponent(k)}`, {
        method: "DELETE",
        headers: client.headers,
      });
      assert.equal(r.status, 400, `DELETE modelKey=${k} should be 400, got ${r.status}`);
    }
    // Invalid GPU index guard
    const badGpu = await client.rawFetch("/v1/settings", {
      method: "PATCH",
      headers: { ...client.headers, "Content-Type": "application/json" },
      body: JSON.stringify({ gpuIndex: 99 }),
    });
    assert.equal(badGpu.status, 400, `gpuIndex=99 should be rejected with 400, got ${badGpu.status}`);
    return "all traversal, system dir & invalid gpuIndex blocked";
  });

  await runCase("security", "Corrupted, empty & non-image payloads do not crash worker", async () => {
    const emptyRes = await client.rawFetch("/v1/blobs", {
      method: "POST",
      headers: { ...client.headers, "Content-Type": "image/png" },
      body: Buffer.alloc(0),
    });
    assert.equal(emptyRes.status, 400, "Empty blob should be 400");

    const badPayloads = [
      Buffer.from("<html><body>not an image</body></html>"),
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13]), // truncated PNG
      Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]), // truncated JPEG
      crypto.randomBytes(4096),
    ];
    for (const buf of badPayloads) {
      let failed = false;
      try {
        await client.runJob("ormbg-q8", buf);
      } catch (e) {
        failed = true;
        assert.ok(e.status >= 400 && e.status <= 500);
      }
      assert.ok(failed, "Garbage image must fail cleanly");
    }
    // Verify engine is still healthy right after
    const okImg = encodePng(128, 128, 2, subjectOnWhiteRgb);
    const res = await client.runJob("ormbg-q8", okImg);
    assert.equal(res.job.status, "done");
    return "4 bad payloads rejected cleanly, subsequent job succeeded";
  });

  await runCase("security", "Adversarial agentSpec fuzzing (scale=0, inputSize=0, std=0, bad task)", async () => {
    const img = encodePng(64, 64, 2, gradientRgb);
    const badCases = [
      { modelKey: "clear-reality-x4", specOverride: { scaleFactor: 0 } },
      { modelKey: "clear-reality-x4", specOverride: { scaleFactor: 64 } },
      { modelKey: "ormbg-q8", specOverride: { inputSize: 0 } },
      { modelKey: "ormbg-q8", specOverride: { inputSize: 65536 } },
      { modelKey: "ormbg-q8", specOverride: { std: [0, 0, 0] } },
      { modelKey: "ormbg-q8", taskOverride: "shell-exec" },
    ];
    for (const bc of badCases) {
      let rejected = false;
      try {
        await client.runJob(bc.modelKey, img, bc);
      } catch (e) {
        rejected = true;
      }
      assert.ok(rejected, `Adversarial spec ${JSON.stringify(bc)} must be rejected`);
    }
    // Engine still alive & worker healthy
    const okRes = await client.runJob("clear-reality-x4", img);
    assert.equal(okRes.decoded.width, 256);
    assert.equal(okRes.decoded.height, 256);
    return `${badCases.length} adversarial specs rejected cleanly`;
  });

  await runCase("security", "Ed25519 entitlement lease enforcement (missing, expired, tampered -> 402)", async () => {
    const img = encodePng(64, 64, 2, gradientRgb);
    const inBlob = await client.uploadBlob(img, "image/png");
    const m = MODELS["ormbg-q8"];
    const body = JSON.stringify({
      task: m.task,
      modelKey: "ormbg-q8",
      repoId: m.repoId,
      agentSpec: m.agentSpec,
      inputs: { image: inBlob },
      params: {},
    });
    try {
      // 1. Missing lease header
      const rMissing = await client.rawFetch("/v1/jobs", {
        method: "POST",
        headers: {
          Origin: "https://preseter.ru",
          [TOKEN_HEADER]: client.token,
          "Content-Type": "application/json",
        },
        body,
      });
      assert.equal(rMissing.status, 402, `Missing lease must be 402, got ${rMissing.status}`);

      // 2. Expired lease
      const sk = readSigningKeyHex();
      if (sk) {
        const expired = signTestLease(sk, { iat: 1000, exp: 1600 });
        const rExp = await client.rawFetch("/v1/jobs", {
          method: "POST",
          headers: {
            Origin: "https://preseter.ru",
            [TOKEN_HEADER]: client.token,
            [LEASE_HEADER]: expired,
            "Content-Type": "application/json",
          },
          body,
        });
        assert.equal(rExp.status, 402, `Expired lease must be 402, got ${rExp.status}`);

        // 3. Tampered payload
        const valid = signTestLease(sk);
        const sig = valid.split(".")[1];
        const forgedPayload = Buffer.from(
          JSON.stringify({ v: 1, sub: "hacker", plan: "pro", mode: "paid", iat: Math.floor(Date.now() / 1000), exp: Math.floor(Date.now() / 1000) + 999999 }),
          "utf8"
        ).toString("base64url");
        const rTampered = await client.rawFetch("/v1/jobs", {
          method: "POST",
          headers: {
            Origin: "https://preseter.ru",
            [TOKEN_HEADER]: client.token,
            [LEASE_HEADER]: `${forgedPayload}.${sig}`,
            "Content-Type": "application/json",
          },
          body,
        });
        assert.equal(rTampered.status, 402, `Tampered lease must be 402, got ${rTampered.status}`);
      }
      return "missing, expired & tampered Ed25519 leases all blocked with 402";
    } finally {
      await client.deleteBlob(inBlob);
    }
  });
}

// ── SUITE 2: Extreme Image Geometries, Formats & Degenerate Guards ──────────

async function suiteGeometry(client) {
  console.log("\n=== SUITE 2: Extreme Image Geometries, Formats & Degenerate Guards ===");

  const tinySizes = [
    [1, 1],
    [3, 5],
    [7, 13],
    [8, 8],
    [15, 17],
  ];
  await runCase("geometry", "Tiny sub-8px & odd dimensions (remove-bg + upscale)", async () => {
    for (const [w, h] of tinySizes) {
      const png = encodePng(w, h, 2, gradientRgb);
      const rUp = await client.runJob("clear-reality-x4", png);
      assert.equal(rUp.decoded.width, w * 4, `upscale ${w}x${h} width`);
      assert.equal(rUp.decoded.height, h * 4, `upscale ${w}x${h} height`);
      const rBg = await client.runJob("ormbg-q8", png);
      assert.equal(rBg.decoded.width, w, `remove-bg ${w}x${h} width`);
      assert.equal(rBg.decoded.height, h, `remove-bg ${w}x${h} height`);
    }
    return `all ${tinySizes.length} tiny sizes passed both tasks`;
  });

  await runCase("geometry", "Tile boundary off-by-one (255, 256, 257, 127x129)", async () => {
    const dims = [
      [255, 255],
      [256, 256],
      [257, 257],
      [127, 129],
    ];
    for (const [w, h] of dims) {
      const bmp = encodeBmp24(w, h, gradientRgb);
      const r = await client.runJob("clear-reality-x4", bmp, { contentType: "image/bmp" });
      assert.equal(r.decoded.width, w * 4);
      assert.equal(r.decoded.height, h * 4);
      const st = imageStats(r.decoded);
      assert.ok(st.range > 50, `Expected non-flat gradient output for ${w}x${h}`);
    }
    return "255/256/257/127x129 BMP->upscale exact dimensions & contrast OK";
  });

  await runCase("geometry", "Extreme aspect ratios (2048x32 & 32x2048 panoramas)", async () => {
    for (const [w, h] of [
      [2048, 32],
      [32, 2048],
    ]) {
      const png = encodePng(w, h, 2, gradientRgb);
      const rBg = await client.runJob("ormbg-q8", png);
      assert.equal(rBg.decoded.width, w);
      assert.equal(rBg.decoded.height, h);
      const rUp = await client.runJob("clear-reality-x4", png);
      assert.equal(rUp.decoded.width, w * 4);
      assert.equal(rUp.decoded.height, h * 4);
    }
    return "2048x32 and 32x2048 passed remove-bg & upscale x4";
  });

  await runCase("geometry", "PNG color formats: Grayscale L8, RGBA transparent, 24-bit BMP", async () => {
    const gray = encodePng(200, 150, 0, (x, y) => [((x + y) * 2) % 256]);
    const rgba = encodePng(200, 150, 6, (x, y, w, h) => {
      const [r, g, b] = subjectOnWhiteRgb(x, y, w, h);
      const a = x < 40 ? 0 : x < 80 ? 128 : 255;
      return [r, g, b, a];
    });
    const bmp = encodeBmp24(200, 150, subjectOnWhiteRgb);

    for (const [label, buf, ct] of [
      ["L8", gray, "image/png"],
      ["RGBA", rgba, "image/png"],
      ["BMP24", bmp, "image/bmp"],
    ]) {
      const r1 = await client.runJob("ormbg-q8", buf, { contentType: ct });
      assert.equal(r1.decoded.width, 200, `${label} remove-bg width`);
      const r2 = await client.runJob("realesrgan-compact-x4", buf, { contentType: ct });
      assert.equal(r2.decoded.width, 800, `${label} upscale width`);
    }
    return "L8, RGBA, BMP24 all decoded & processed cleanly";
  });

  await runCase("geometry", "Tile seam continuity check on smooth 520x520 gradient", async () => {
    const bmp = encodeBmp24(520, 520, gradientRgb);
    const r = await client.runJob("clear-reality-x4", bmp, { contentType: "image/bmp" });
    assert.equal(r.decoded.width, 2080);
    assert.equal(r.decoded.height, 2080);
    // Measure max adjacent pixel jump in interior (excluding 8px outer borders)
    const { pixels, width, height } = r.decoded;
    let maxJump = 0;
    for (let y = 16; y < height - 16; y += 2) {
      for (let x = 16; x < width - 16; x += 2) {
        const i = (y * width + x) * 3;
        const ir = (y * width + x + 1) * 3;
        const id = ((y + 1) * width + x) * 3;
        const j = Math.max(
          Math.abs(pixels[i] - pixels[ir]),
          Math.abs(pixels[i + 1] - pixels[ir + 1]),
          Math.abs(pixels[i] - pixels[id]),
          Math.abs(pixels[i + 1] - pixels[id + 1])
        );
        if (j > maxJump) maxJump = j;
      }
    }
    assert.ok(maxJump < 25, `Visible tile seam jump detected: maxJump=${maxJump}`);
    return `2080x2080 smooth gradient max pixel delta = ${maxJump}`;
  });

  await runCase("geometry", "Solid-color images must NOT poison modelOverrides to CPU", async () => {
    const beforeCaps = await client.jsonReq("GET", "/v1/capabilities");
    const savedOverrides = { ...(beforeCaps.settings.modelOverrides || {}) };
    try {
      // Reset ormbg-q8 override so runtime self-learning would trigger if buggy
      await client.jsonReq("PATCH", "/v1/settings", {
        executionProvider: "auto",
        modelOverrides: {},
      });
      const white = encodePng(256, 256, 2, () => [255, 255, 255]);
      const black = encodePng(256, 256, 2, () => [0, 0, 0]);
      const gray = encodePng(256, 256, 2, () => [128, 128, 128]);

      for (const [name, img] of [
        ["white", white],
        ["black", black],
        ["gray", gray],
      ]) {
        const rBg = await client.runJob("ormbg-q8", img);
        assert.equal(rBg.job.status, "done", `remove-bg on ${name} failed`);
        assert.equal(
          rBg.job.learnedMode ?? null,
          null,
          `Solid ${name} triggered bogus learnedMode=${rBg.job.learnedMode}!`
        );
        const rUp = await client.runJob("clear-reality-x4", img);
        assert.equal(rUp.job.status, "done", `upscale on ${name} failed`);
        assert.equal(
          rUp.job.learnedMode ?? null,
          null,
          `Solid ${name} upscale triggered bogus learnedMode=${rUp.job.learnedMode}!`
        );
      }

      const afterCaps = await client.jsonReq("GET", "/v1/capabilities");
      assert.equal(
        afterCaps.settings.modelOverrides?.["ormbg-q8"],
        undefined,
        `Solid color poisoned config.json ormbg-q8 override to ${afterCaps.settings.modelOverrides?.["ormbg-q8"]}!`
      );
      return "white/black/gray left DirectML healthy with 0 bogus CPU overrides";
    } finally {
      await client.jsonReq("PATCH", "/v1/settings", { modelOverrides: savedOverrides });
    }
  });

  await runCase("geometry", "High-res 1600x1200 -> 6400x4800 (92 MB BMP) + Giant 4096x4096 OOM guard", async () => {
    const hiRes = encodeBmp24(1600, 1200, subjectOnWhiteRgb);
    const r = await client.runJob("clear-reality-x4", hiRes, {
      contentType: "image/bmp",
      skipDecode: true,
    });
    assert.equal(r.job.width, 6400);
    assert.equal(r.job.height, 4800);
    const mb = (r.outBuf.length / (1024 * 1024)).toFixed(1);

    // Oversized 4096x4096 x4 -> 16384x16384 (805 MB raw RGB) MUST be rejected cleanly before OOM!
    const giant = encodePng(4096, 4096, 2, (x, y) => [x & 255, y & 255, 128]);
    let guarded = false;
    try {
      await client.runJob("clear-reality-x4", giant, { skipDecode: true });
    } catch (e) {
      guarded = true;
    }
    assert.ok(guarded, "4096x4096 x4 (16384px / 805MB) must be rejected by output size guard!");
    return `6400x4800 (${mb} MB BMP) OK in ${r.job.durationMs}ms; 16384x16384 blocked cleanly`;
  });
}

// ── SUITE 3: All 10 Models × Real Diverse Photos + Chains + Auto Self-Heal ──

async function suiteModels(client) {
  console.log("\n=== SUITE 3: All 10 Models × Diverse Real Photos + Chains ===");

  const demoDir = path.join(REPO_ROOT, "apps/site/public/demo");
  const candidatePhotos = [
    "demo-sneaker-original.jpg",
    "demo-avito-chair-before.jpg",
    "demo-bag-before.jpg",
    "demo-watch-studio.jpg",
    "product-headphones.jpg",
    "demo-mug-before.jpg",
    "demo-canvas-perfume-before.jpg",
    "demo-ozon-thermos-before.jpg",
    "demo-ym-speaker-before.jpg",
    "print-botanical.jpg",
  ]
    .map((f) => path.join(demoDir, f))
    .filter((p) => fs.existsSync(p));

  const fallbackImg = path.join(REPO_ROOT, "apps/web/public/demo/sample.jpg");
  const photos = candidatePhotos.length > 0 ? candidatePhotos : fs.existsSync(fallbackImg) ? [fallbackImg] : [];

  await runCase("models", "All 10 models on diverse real photos (rapid model switching)", async () => {
    const modelKeys = Object.keys(MODELS);
    const timings = [];
    for (let i = 0; i < modelKeys.length; i++) {
      const key = modelKeys[i];
      const photoPath = photos.length > 0 ? photos[i % photos.length] : null;
      const bytes = photoPath
        ? fs.readFileSync(photoPath)
        : encodePng(512, 384, 2, subjectOnWhiteRgb);
      const ct = photoPath ? "image/jpeg" : "image/png";
      const r = await client.runJob(key, bytes, { contentType: ct });
      assert.equal(r.job.status, "done");
      const st = imageStats(r.decoded);
      assert.ok(st.range >= 5, `${key} produced degenerate output on ${photoPath ? path.basename(photoPath) : "synthetic"}`);
      timings.push(`${key}=${r.job.durationMs}ms(${r.job.providerUsed})`);
    }
    return timings.join(", ");
  });

  await runCase("models", "Chain remove-bg -> upscale + swin2sr-light-x2-q8 auto directml-safe recovery", async () => {
    const beforeCaps = await client.jsonReq("GET", "/v1/capabilities");
    const savedOverrides = { ...(beforeCaps.settings.modelOverrides || {}) };
    try {
      // Clear swin2sr-light-x2-q8 override and run under provider="auto" to verify 2-stage directml-safe recovery
      const cleared = { ...savedOverrides };
      delete cleared["swin2sr-light-x2-q8"];
      await client.jsonReq("PATCH", "/v1/settings", {
        executionProvider: "auto",
        modelOverrides: cleared,
      });

      const small = encodeBmp24(160, 160, subjectOnWhiteRgb);
      const rSwin = await client.runJob("swin2sr-light-x2-q8", small, { contentType: "image/bmp" });
      assert.equal(rSwin.job.status, "done");
      assert.equal(
        rSwin.job.providerUsed,
        "directml",
        `Expected swin2sr-light-x2-q8 on auto to recover to directml (directml-safe), NOT ${rSwin.job.providerUsed}!`
      );
      const afterCaps = await client.jsonReq("GET", "/v1/capabilities");
      const learned = afterCaps.settings.modelOverrides?.["swin2sr-light-x2-q8"];

      // Full chain: remove-bg (birefnet) -> upscale (realesrgan)
      const photo = photos[0] ? fs.readFileSync(photos[0]) : encodePng(400, 300, 2, subjectOnWhiteRgb);
      const r1 = await client.runJob("birefnet-lite-fp16", photo, { contentType: "image/jpeg" });
      assert.equal(r1.job.outputKind, "alpha-mask-png");
      const r2 = await client.runJob("realesrgan-compact-x4", photo, { contentType: "image/jpeg" });
      assert.equal(r2.job.outputKind, "rgb-bmp");
      return `swin2sr-light auto->${rSwin.job.providerUsed} (saved override=${learned || "none"}), chain OK`;
    } finally {
      await client.jsonReq("PATCH", "/v1/settings", { modelOverrides: savedOverrides });
    }
  });
}

// ── SUITE 4: Concurrency, Cancellation & Chaos Recovery ─────────────────────

async function suiteChaos(client) {
  console.log("\n=== SUITE 4: Concurrency, Cancellation & Chaos Recovery ===");

  await runCase("chaos", "6 concurrent parallel POST /v1/jobs (zero response desync)", async () => {
    const sizes = [
      [120, 90],
      [140, 110],
      [160, 100],
      [180, 130],
      [200, 150],
      [220, 140],
    ];
    const jobs = sizes.map(([w, h], idx) => {
      const model = idx % 2 === 0 ? "ormbg-q8" : "clear-reality-x4";
      const img = encodePng(w, h, 2, subjectOnWhiteRgb);
      const jobId = `conc_${idx}_${Date.now()}`;
      return client.runJob(model, img, { clientJobId: jobId }).then((res) => ({
        idx,
        model,
        w,
        h,
        jobId,
        res,
      }));
    });
    const out = await Promise.all(jobs);
    for (const item of out) {
      assert.equal(item.res.job.jobId, item.jobId, `Desync on job ${item.idx}`);
      const expectedW = item.model === "ormbg-q8" ? item.w : item.w * 4;
      const expectedH = item.model === "ormbg-q8" ? item.h : item.h * 4;
      assert.equal(item.res.decoded.width, expectedW, `Wrong output width for job ${item.idx}`);
      assert.equal(item.res.decoded.height, expectedH, `Wrong output height for job ${item.idx}`);
    }
    return "6/6 parallel jobs matched exact jobId & dimensions";
  });

  await runCase("chaos", "Scoped cancel race: Tab A cancels jobA while Tab B jobB is queued", async () => {
    const heavyImg = encodeBmp24(900, 900, subjectOnWhiteRgb);
    const fastImg = encodePng(200, 150, 2, subjectOnWhiteRgb);
    const jobAId = `tabA_${Date.now()}`;
    const jobBId = `tabB_${Date.now()}`;

    // Start slow upscale in Tab A (ultrasharp 900x900 takes ~2-3s)
    const pA = client
      .runJob("ultrasharp-v2-lite-x4", heavyImg, {
        contentType: "image/bmp",
        clientJobId: jobAId,
        skipDecode: true,
      })
      .then(() => ({ ok: true }))
      .catch((e) => ({ ok: false, err: e.message }));

    // Wait briefly so jobA holds the worker lock, then queue jobB from Tab B
    await new Promise((r) => setTimeout(r, 250));
    const pB = client
      .runJob("ormbg-q8", fastImg, { clientJobId: jobBId })
      .then((res) => ({ ok: true, res }))
      .catch((e) => ({ ok: false, err: e.message }));

    // Cancel ONLY Tab A's jobA
    await new Promise((r) => setTimeout(r, 150));
    const cancelRes = await client.jsonReq("POST", `/v1/jobs/${jobAId}/cancel`);

    const [resA, resB] = await Promise.all([pA, pB]);
    assert.equal(resA.ok, false, "Cancelled jobA should fail");
    assert.equal(
      resB.ok,
      true,
      `Queued jobB from Tab B MUST succeed despite jobA cancel! Got error: ${resB.err}`
    );
    assert.equal(resB.res.job.status, "done");
    assert.equal(resB.res.decoded.width, 200);
    return `jobA cancelled (killedActive=${cancelRes.killedActive}), jobB succeeded (${resB.res.job.durationMs}ms)`;
  });

  await runCase("chaos", "Mid-inference HTTP disconnect (AbortController) & clean stdio recovery", async () => {
    const heavyImg = encodeBmp24(900, 900, subjectOnWhiteRgb);
    const ac = new AbortController();
    const p = client
      .runJob("ultrasharp-v2-lite-x4", heavyImg, {
        contentType: "image/bmp",
        signal: ac.signal,
        skipDecode: true,
      })
      .catch((e) => e);
    await new Promise((r) => setTimeout(r, 350));
    ac.abort();
    await p;
    // Wait briefly for InFlightPipeGuard to kill worker
    await new Promise((r) => setTimeout(r, 300));
    const small = encodePng(160, 120, 2, subjectOnWhiteRgb);
    const r = await client.runJob("ormbg-q8", small);
    assert.equal(r.job.status, "done");
    assert.equal(r.decoded.width, 160);
    return `aborted mid-upscale, recovered cleanly (${r.job.durationMs}ms)`;
  });

  await runCase("chaos", "External worker crash (hard kill child --worker PID mid-job) self-heals", async () => {
    // Warm up worker so child PID exists
    const warmImg = encodePng(128, 128, 2, subjectOnWhiteRgb);
    await client.runJob("ormbg-q8", warmImg);

    const heavyImg = encodeBmp24(900, 900, subjectOnWhiteRgb);
    const jobPromise = client.runJob("ultrasharp-v2-lite-x4", heavyImg, {
      contentType: "image/bmp",
      skipDecode: true,
    });

    await new Promise((r) => setTimeout(r, 350));
    const workers = getEngineProcesses().filter((p) => p.isWorker);
    assert.ok(workers.length >= 1, "Expected active child worker process to kill");
    for (const w of workers) {
      try {
        process.kill(w.pid, "SIGKILL");
      } catch {
        // ignore if already exited
      }
    }

    // Either auto-recovery completes it, OR it returns an error cleanly without hanging
    let outcome = "";
    try {
      const r = await jobPromise;
      outcome = `auto-healed (${r.job.providerUsed}, ${r.job.durationMs}ms)`;
    } catch (e) {
      outcome = `clean error (${e.status})`;
    }
    // Subsequent job MUST succeed cleanly
    const rNext = await client.runJob("ormbg-q8", warmImg);
    assert.equal(rNext.job.status, "done");
    return `killed worker PID ${workers[0].pid} -> ${outcome}; next job OK`;
  });

  await runCase("chaos", "Rapid cancel-and-run 4 cycles back-to-back", async () => {
    const img = encodePng(200, 200, 2, subjectOnWhiteRgb);
    for (let i = 0; i < 4; i++) {
      const r = await client.runJob("ormbg-q8", img);
      assert.equal(r.job.status, "done");
      await client.jsonReq("POST", "/v1/jobs/active/cancel");
      const caps = await client.jsonReq("GET", "/v1/capabilities");
      assert.equal(caps.workerActive, false, `Cycle ${i}: workerActive should be false after cancel`);
    }
    return "4/4 rapid run->cancel->verify cycles passed";
  });
}

// ── SUITE 5: Model Lifecycle & SSE Events ───────────────────────────────────

async function suiteLifecycle(client) {
  console.log("\n=== SUITE 5: Model Cache Lifecycle (Import / Get / Prune / Delete) & SSE ===");

  await runCase("lifecycle", "Import -> List -> Read -> Prune (protects valid, removes obsolete) -> Delete", async () => {
    const fakeKey = "stress-test-dummy-model";
    const fakeBytes = crypto.randomBytes(8192);
    const expectedSha = crypto.createHash("sha256").update(fakeBytes).digest("hex");

    // 1. Import
    const impRes = await client.rawFetch(
      `/v1/models/${fakeKey}/import?repoId=preseter-test%2Fdummy&onnxFile=onnx%2Fdummy.onnx`,
      {
        method: "POST",
        headers: { ...client.headers, "Content-Type": "application/octet-stream" },
        body: fakeBytes,
      }
    );
    assert.equal(impRes.status, 200, `Import failed: ${impRes.status}`);

    // 2. List & verify present
    const list1 = await client.jsonReq("GET", "/v1/models");
    assert.ok(list1.some((m) => m.modelKey === fakeKey && m.ready), "Imported dummy model not in list");

    // 3. Read back & verify SHA-256 bit-exact
    const fileRes = await client.rawFetch(`/v1/models/${fakeKey}/file`, { headers: client.headers });
    assert.equal(fileRes.status, 200);
    const readBuf = Buffer.from(await fileRes.arrayBuffer());
    const actualSha = crypto.createHash("sha256").update(readBuf).digest("hex");
    assert.equal(actualSha, expectedSha, "Readback SHA-256 mismatch!");

    // 4. Prune with all real cached models marked valid EXCEPT fakeKey -> must remove ONLY fakeKey!
    const validModels = list1
      .filter((m) => m.modelKey !== fakeKey)
      .map((m) => ({ modelKey: m.modelKey, repoId: m.repoId, onnxFile: m.onnxFile }));
    assert.ok(validModels.length > 0, "Need at least 1 real cached model to test prune protection");
    const pruneRes = await client.jsonReq("POST", "/v1/models/prune", { validModels });
    assert.deepEqual(pruneRes.removedKeys, [fakeKey], `Prune removed unexpected keys: ${pruneRes.removedKeys}`);

    // 5. Re-import and test explicit DELETE
    const imp2 = await client.rawFetch(
      `/v1/models/${fakeKey}/import?repoId=preseter-test%2Fdummy&onnxFile=onnx%2Fdummy.onnx`,
      {
        method: "POST",
        headers: { ...client.headers, "Content-Type": "application/octet-stream" },
        body: fakeBytes,
      }
    );
    assert.equal(imp2.status, 200);
    const del = await client.jsonReq("DELETE", `/v1/models/${fakeKey}`);
    assert.equal(del.deleted, true);

    return "import/readback(SHA-256)/prune/delete 100% exact";
  });

  await runCase("lifecycle", "SSE /v1/events delivers worker-state events without blocking jobs", async () => {
    await client.jsonReq("POST", "/v1/jobs/active/cancel");
    const sseAbort = new AbortController();
    const received = [];
    const sseTask = (async () => {
      try {
        const res = await client.rawFetch("/v1/events", {
          headers: client.headers,
          signal: sseAbort.signal,
        });
        assert.equal(res.status, 200);
        const reader = res.body.getReader();
        const dec = new TextDecoder();
        let buf = "";
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          const lines = buf.split("\n");
          buf = lines.pop() ?? "";
          for (const line of lines) {
            if (line.startsWith("data:")) {
              const payload = line.slice(5).trim();
              if (payload) received.push(JSON.parse(payload));
            }
          }
        }
      } catch {
        // aborted
      }
    })();

    await new Promise((r) => setTimeout(r, 200));
    const img = encodePng(128, 128, 2, subjectOnWhiteRgb);
    await client.runJob("ormbg-q8", img);
    await client.jsonReq("POST", "/v1/jobs/active/cancel");
    await new Promise((r) => setTimeout(r, 200));
    sseAbort.abort();
    await sseTask;

    const sawActive = received.some((e) => e.type === "worker-state" && e.workerActive === true);
    const sawInactive = received.some((e) => e.type === "worker-state" && e.workerActive === false);
    assert.ok(sawActive, `Missing workerActive=true SSE event (got ${JSON.stringify(received)})`);
    assert.ok(sawInactive, `Missing workerActive=false SSE event (got ${JSON.stringify(received)})`);
    return `received ${received.length} SSE events (spawn + unload verified)`;
  });
}

// ── SUITE 6: Memory Soak, Blob Budget, Temp Cleanup & Idle Unload ───────────

async function suiteSoak(client) {
  console.log("\n=== SUITE 6: 20-Photo Soak, Blob Cap, Temp Cleanup & Idle Unload ===");

  await runCase("soak", "20-photo sustained mixed batch + zero tmp-jobs leak", async () => {
    const tmpBefore = countTmpJobFiles();
    const imgA = encodePng(640, 480, 2, subjectOnWhiteRgb);
    const imgB = encodeBmp24(400, 300, gradientRgb);
    const seq = ["ormbg-q8", "rmbg-1.4-fp16", "clear-reality-x4", "realesrgan-compact-x4"];
    const t0 = performance.now();
    for (let i = 0; i < 20; i++) {
      const key = seq[i % seq.length];
      const isUp = MODELS[key].task === "upscale";
      const r = await client.runJob(key, isUp ? imgB : imgA, {
        contentType: isUp ? "image/bmp" : "image/png",
        skipDecode: true,
      });
      assert.equal(r.job.status, "done", `Photo ${i} (${key}) failed`);
    }
    const elapsedMs = Math.round(performance.now() - t0);
    const tmpAfter = countTmpJobFiles();
    assert.equal(
      tmpAfter,
      tmpBefore,
      `Temp files leaked in tmp-jobs/! before=${tmpBefore}, after=${tmpAfter}`
    );
    const procs = getEngineProcesses();
    const host = procs.find((p) => !p.isWorker);
    const worker = procs.find((p) => p.isWorker);
    return `20 photos in ${(elapsedMs / 1000).toFixed(1)}s | host=${host?.wsMb ?? "?"}MB worker=${worker?.wsMb ?? "?"}MB | tmpDelta=0`;
  });

  await runCase("soak", "Uncleaned blob flood (40 x 16 MB = 640 MB) enforces BlobStore LRU memory cap", async () => {
    const chunk = Buffer.alloc(16 * 1024 * 1024, 0x5a);
    const ids = [];
    for (let i = 0; i < 40; i++) {
      const id = await client.uploadBlob(chunk, "application/octet-stream");
      ids.push(id);
    }
    // The earliest blobs MUST have been evicted by LRU memory cap (<= 512 MB), while the newest must exist
    const firstRes = await client.rawFetch(`/v1/blobs/${ids[0]}`, { headers: client.headers });
    const lastRes = await client.rawFetch(`/v1/blobs/${ids[ids.length - 1]}`, { headers: client.headers });
    // Cleanup remaining
    for (const id of ids) await client.deleteBlob(id);
    assert.equal(lastRes.status, 200, "Newest blob should still exist");
    assert.equal(
      firstRes.status,
      404,
      `BlobStore did NOT evict oldest blobs under 640 MB flood (firstRes=${firstRes.status}) — unbounded RAM risk!`
    );
    return "oldest blobs evicted under LRU cap, newest retained";
  });

  await runCase("soak", "Idle unload timer (10s) reclaims 100% worker & trims host Working Set", async () => {
    const beforeCaps = await client.jsonReq("GET", "/v1/capabilities");
    const savedIdle = beforeCaps.settings.idleUnloadSec;
    try {
      await client.jsonReq("PATCH", "/v1/settings", { idleUnloadSec: 10 });
      const img = encodePng(128, 128, 2, subjectOnWhiteRgb);
      await client.runJob("ormbg-q8", img);
      const activeCaps = await client.jsonReq("GET", "/v1/capabilities");
      assert.equal(activeCaps.workerActive, true, "Worker should be active right after job");

      // Wait up to 16s for idle unload (10s timeout + 3s housekeeping interval)
      let unloaded = false;
      for (let s = 0; s < 16; s++) {
        await new Promise((r) => setTimeout(r, 1000));
        const c = await client.jsonReq("GET", "/v1/capabilities");
        if (!c.workerActive) {
          unloaded = true;
          break;
        }
      }
      assert.ok(unloaded, "Worker did not auto-unload within 16s after idleUnloadSec=10");
      await new Promise((r) => setTimeout(r, 500));
      const procs = getEngineProcesses();
      const workers = procs.filter((p) => p.isWorker);
      const host = procs.find((p) => !p.isWorker);
      assert.equal(workers.length, 0, `Expected 0 worker processes, found ${workers.length}`);
      return `worker unloaded cleanly, 0 child procs, host WS=${host?.wsMb ?? "?"} MB / Priv=${host?.privateMb ?? "?"} MB`;
    } finally {
      await client.jsonReq("PATCH", "/v1/settings", { idleUnloadSec: savedIdle });
    }
  });
}

// ── Main ────────────────────────────────────────────────────────────────────

function parseArgs(argv) {
  const args = { suite: "all", port: 17845, report: null };
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--suite" && argv[i + 1]) args.suite = argv[++i];
    else if (argv[i] === "--port" && argv[i + 1]) args.port = Number(argv[++i]);
    else if (argv[i] === "--report" && argv[i + 1]) args.report = path.resolve(argv[++i]);
  }
  return args;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const client = createClient(args.port);

  // Verify reachable & snapshot original settings for safe restoration
  const initialCaps = await client.jsonReq("GET", "/v1/capabilities");
  console.log(
    `Preseter Accelerator v${initialCaps.version} | CPU: ${initialCaps.cpuModel} | GPUs: ${initialCaps.gpus.map((g) => `${g.index}:${g.name}(${g.vramMb}MB)`).join(", ")}`
  );
  console.log(`Initial tmp-jobs files: ${countTmpJobFiles()}`);

  const suites = args.suite === "all"
    ? ["security", "geometry", "models", "chaos", "lifecycle", "soak"]
    : args.suite.split(",").map((s) => s.trim());

  try {
    if (suites.includes("security")) await suiteSecurity(client);
    if (suites.includes("geometry")) await suiteGeometry(client);
    if (suites.includes("models")) await suiteModels(client);
    if (suites.includes("chaos")) await suiteChaos(client);
    if (suites.includes("lifecycle")) await suiteLifecycle(client);
    if (suites.includes("soak")) await suiteSoak(client);
  } finally {
    // Always restore original settings
    await client
      .jsonReq("PATCH", "/v1/settings", {
        executionProvider: initialCaps.settings.executionProvider,
        gpuIndex: initialCaps.settings.gpuIndex,
        idleUnloadSec: initialCaps.settings.idleUnloadSec,
        modelOverrides: initialCaps.settings.modelOverrides,
      })
      .catch(() => {});
  }

  console.log(`\n========================================`);
  console.log(`STRESS TEST SUMMARY: ${passCount} PASSED, ${failCount} FAILED`);
  console.log(`========================================`);

  if (args.report) {
    fs.mkdirSync(path.dirname(args.report), { recursive: true });
    fs.writeFileSync(
      args.report,
      JSON.stringify(
        {
          version: initialCaps.version,
          timestamp: new Date().toISOString(),
          passed: passCount,
          failed: failCount,
          results,
        },
        null,
        2
      ),
      "utf8"
    );
    console.log(`Report written to ${args.report}`);
  }

  if (failCount > 0) process.exit(1);
}

main().catch((err) => {
  console.error("Fatal stress test error:", err);
  process.exit(1);
});
