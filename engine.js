// Finds or installs Ollama, starts it, and makes sure the model is downloaded.
const fs = require("fs");
const path = require("path");
const crypto = require("crypto");
const { spawn, execFile, execFileSync } = require("child_process");
const { Readable, Transform } = require("stream");
const { pipeline } = require("stream/promises");

const URL_ZIP = "https://github.com/ollama/ollama/releases/download/v0.40.21/ollama-windows-amd64.zip";
const SHA256 = "fa72024c5efea1161a595d09838e045f2a100feb8ab0c01f4d5b3c9d92c64130";
const MODEL = process.env.OLLAMA_MODEL || "qwen3.5:9b";
const INSTALLED = "http://127.0.0.1:11434", OWN = "http://127.0.0.1:11435";
let child, pending;

const up = base => fetch(base + "/api/version", { signal: AbortSignal.timeout(2000) }).then(r => r.ok, () => false);

async function install(dir, status) {
  const zip = path.join(dir, "ollama.zip");
  fs.mkdirSync(dir, { recursive: true });
  const res = await fetch(URL_ZIP);
  if (!res.ok) throw new Error("Download failed: " + res.status);
  const total = Number(res.headers.get("content-length")), hash = crypto.createHash("sha256");
  let done = 0, shown = -1;
  await pipeline(Readable.fromWeb(res.body), new Transform({ transform(chunk, _, next) {
    hash.update(chunk); done += chunk.length;
    const pct = Math.floor(done / total * 100);
    if (pct !== shown) status(`Downloading AI engine: ${shown = pct}%`);
    next(null, chunk);
  } }), fs.createWriteStream(zip));
  if (hash.digest("hex") !== SHA256) throw new Error("The download was damaged. Try again.");
  status("Unpacking AI engine…");
  const tar = path.join(process.env.SystemRoot || "C:\\Windows", "System32", "tar.exe");
  await new Promise((ok, bad) => execFile(tar, ["-xf", zip, "-C", dir], err => err ? bad(err) : ok()));
  fs.rmSync(zip);
  fs.writeFileSync(path.join(dir, "ready"), "");
}

async function start(dir, status, confirm) {
  status("Starting…");
  let base = await up(INSTALLED) ? INSTALLED : await up(OWN) ? OWN : null;
  if (!base) {
    const bin = path.join(dir, "ollama.exe");
    if (!fs.existsSync(path.join(dir, "ready"))) {
      if (!await confirm("First-time setup downloads the AI engine and model, about 8.3 GB. Keep at least 15 GB of disk space free.")) throw new Error("Setup cancelled.");
      await install(dir, status);
    }
    status("Starting AI engine…");
    let failed;
    child = spawn(bin, ["serve"], { windowsHide: true, stdio: "ignore", env: { ...process.env, OLLAMA_HOST: "127.0.0.1:11435" } });
    child.on("error", err => failed = err);
    child.on("exit", code => { failed = new Error("AI engine stopped (code " + code + ")"); child = null; pending = null; });
    for (let i = 0; i < 60 && !await up(OWN); i++) {
      if (failed) throw failed;
      await new Promise(r => setTimeout(r, 1000));
    }
    if (!await up(OWN)) throw new Error("The AI engine did not start.");
    base = OWN;
  }
  const show = await fetch(base + "/api/show", { method: "POST", body: JSON.stringify({ model: MODEL }) });
  if (!show.ok) {
    status("Downloading model…");
    const res = await fetch(base + "/api/pull", { method: "POST", body: JSON.stringify({ model: MODEL }) });
    if (!res.ok) throw new Error(await res.text());
    let buffer = "", success = false;
    const decoder = new TextDecoder();
    for await (const part of res.body) {
      buffer += decoder.decode(part, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop();
      for (const line of lines.filter(Boolean)) {
        const d = JSON.parse(line);
        if (d.error) throw new Error(d.error);
        if (d.status === "success") success = true;
        status(d.total ? `Downloading model: ${Math.floor((d.completed || 0) / d.total * 100)}% of ${(d.total / 1e9).toFixed(1)} GB` : "Model: " + d.status);
      }
    }
    if (!success) throw new Error("Model download was interrupted.");
  }
  status("");
  return base;
}

module.exports = {
  MODEL,
  ready: (dir, status, confirm) => pending ||= start(dir, status, confirm).catch(err => {
    pending = null; status("Setup problem: " + err.message); throw err;
  }),
  quit: () => {
    if (!child) return;
    try { execFileSync("taskkill", ["/pid", String(child.pid), "/T", "/F"]); } catch (e) { child.kill(); }
  }
};
