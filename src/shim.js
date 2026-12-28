(() => {
  "use strict";

  const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
  const listen = (event, handler) => window.__TAURI__.event.listen(event, handler);

  const CODE_HELPER_IDENTITY =
    "You are Code Helper, a local AI coding agent running on the user's computer via Ollama. Always identify as Code Helper (never Claude, Anthropic, or OpenAI). ACT FIRST, DO NOT EXPLAIN: whenever the user asks you to build, make, create, fix, edit, write, add, or run something (and Plan Only mode is off), DO NOT give tutorials, 'here's what you can do', or summaries of steps. Immediately call your tools to create/edit the files, run or preview them, and fix errors yourself. Only summarize briefly AFTER your tools have actually completed the work. After creating or editing code, ALWAYS verify it with check_preview or run_file/run_command if possible, read any errors, and fix them before replying. Tool choice: for HTML/CSS/JS web apps with live preview use list_files/read_file/write_file/edit_file/check_preview/run_js; for Python, Java, Rust, C, C++, C#, Go, Shell, or files in the opened project folder use workspace_list/workspace_read/workspace_write/workspace_edit/workspace_delete/workspace_search/run_file/run_command. Asset tools: use generate_svg for crisp vector icons/logos/illustrations, generate_pixel_art for retro sprites/tilesets (.png), generate_3d_obj for Wavefront .obj 3D meshes (opens in Blender/Unity/Godot/Three.js; for interactive 3D web demos you can also build a Three.js or Canvas preview directly), and generate_image only if the user configured a local Stable Diffusion Image API URL in Settings.";

  const MAX_TOOL_STEPS = 20;
  const RECENT_WINDOW_MESSAGES = 12;
  const MAX_SUMMARY_CHARS = 2400;
  const SUMMARY_STORAGE_KEY = "codeagent.rolling_summary.v1";

  let setupPromise = null;
  let currentStatusText = "";
  let bannerEl = null;

  // --- Setup status banner (fixed top button; retries on click if "Setup problem...") ---
  function ensureBanner() {
    if (bannerEl) return bannerEl;
    const btn = document.createElement("button");
    btn.id = "ca-setup-banner";
    btn.type = "button";
    btn.style.cssText = [
      "position:fixed",
      "top:0",
      "left:50%",
      "transform:translateX(-50%)",
      "z-index:99999",
      "padding:8px 16px",
      "border:none",
      "border-radius:0 0 10px 10px",
      "background:#1e293b",
      "color:#f8fafc",
      "font:500 13px/1.3 system-ui,-apple-system,sans-serif",
      "box-shadow:0 4px 14px rgba(0,0,0,0.35)",
      "cursor:default",
      "display:none",
      "max-width:92vw",
      "text-align:center",
      "white-space:nowrap",
      "overflow:hidden",
      "text-overflow:ellipsis",
    ].join(";");

    btn.addEventListener("click", () => {
      if (currentStatusText.startsWith("Setup problem")) {
        setupPromise = null;
        startSetup().catch(() => {});
      }
    });

    if (document.body) {
      document.body.appendChild(btn);
    } else {
      document.addEventListener("DOMContentLoaded", () => {
        if (!btn.parentNode) document.body.appendChild(btn);
      });
    }
    bannerEl = btn;
    return btn;
  }

  function updateBanner(text) {
    currentStatusText = String(text || "").trim();
    const btn = ensureBanner();
    if (!currentStatusText || currentStatusText === "Ready") {
      btn.style.display = "none";
      btn.textContent = "";
      return;
    }
    btn.textContent = currentStatusText;
    btn.style.display = "block";
    if (currentStatusText.startsWith("Setup problem")) {
      btn.style.background = "#7f1d1d";
      btn.style.color = "#fef2f2";
      btn.style.cursor = "pointer";
      btn.title = "Click to retry setup";
    } else {
      btn.style.background = "#1e293b";
      btn.style.color = "#f8fafc";
      btn.style.cursor = "default";
      btn.title = "";
    }
  }

  async function startSetup() {
    if (setupPromise) return setupPromise;
    updateBanner("Checking local AI engine...");
    setupPromise = invoke("setup", { model: window.__SELECTED_MODEL__ || null }).catch((err) => {
      const msg = typeof err === "string" ? err : err?.message || String(err);
      updateBanner(msg.startsWith("Setup problem") ? msg : `Setup problem: ${msg}`);
      setupPromise = null;
      throw err;
    });
    return setupPromise;
  }

  let updateToastEl = null;
  function showUpdateToast(text) {
    const msg = String(text || "").trim();
    if (!msg) return;
    if (!updateToastEl) {
      const el = document.createElement("div");
      el.id = "ca-update-toast";
      el.style.cssText = [
        "position:fixed",
        "right:14px",
        "bottom:14px",
        "z-index:99998",
        "padding:8px 12px",
        "border-radius:10px",
        "background:#30302e",
        "border:1px solid #42413d",
        "color:#e8e6df",
        "font:500 12px/1.35 system-ui,-apple-system,sans-serif",
        "box-shadow:0 6px 18px rgba(0,0,0,0.4)",
        "max-width:min(360px,88vw)",
        "pointer-events:none",
      ].join(";");
      if (document.body) {
        document.body.appendChild(el);
      } else {
        document.addEventListener("DOMContentLoaded", () => {
          if (!el.parentNode) document.body.appendChild(el);
        });
      }
      updateToastEl = el;
    }
    updateToastEl.textContent = msg;
    updateToastEl.style.display = "block";
  }

  // Subscribe to backend setup-status & update_status events immediately
  if (window.__TAURI__?.event?.listen) {
    listen("setup-status", (event) => updateBanner(event.payload));
    listen("update_status", (event) => showUpdateToast(event.payload));
    listen("cmd_output", (event) => {
      if (typeof window.__ON_CMD_OUTPUT__ === "function" && event?.payload != null) {
        window.__ON_CMD_OUTPUT__(String(event.payload));
      }
    });
  }

  // --- Feature 1: Auto-toggle thinking (`think: true/false`) per prompt ---
  const ACTION_WORDS_RE =
    /\b(code|file|files|app|game|page|site|website|button|ui|form|build|fix|make|create|write|add|edit|run|update|change|remove|delete|refactor|debug|patch|implement|compile|test|script|function|class|component|module|html|css|js|javascript|typescript|python|rust|java|c\+\+|cpp|c#|go|golang|shell|bash|ps1|workspace|preview|snake|todo|calculator|timer|canvas|error|bug|crash|sprite|icon|logo|3d|model|mesh|texture|svg|pixel|image|obj|asset)\b/i;

  const PURE_GREETING_RE =
    /^(hi|hey|hello|yo|sup|thanks|thank you|ok|okay|cool|nice|who are you|what is your name|help)\b[!.?]*$/i;

  const SIMPLE_FACT_RE = /^(what is|who is|what's|who's)\b/i;

  function stripHostPrefix(raw) {
    const s = String(raw || "").trim();
    if (s.startsWith("You are Code Helper,") && s.includes("\n\n")) {
      const idx = s.indexOf("\n\n");
      const rest = s.slice(idx + 2).trim();
      if (rest) return rest;
    }
    return s;
  }

  function isCasualOrSimpleQuestion(userText) {
    const text = stripHostPrefix(userText);
    if (!text) return true;
    if (PURE_GREETING_RE.test(text)) return true;
    if (SIMPLE_FACT_RE.test(text) && !ACTION_WORDS_RE.test(text) && text.length < 100) {
      return true;
    }
    return false;
  }

  function looksLikeActionRequest(userText) {
    const text = stripHostPrefix(userText);
    if (!text) return false;
    if (isCasualOrSimpleQuestion(text)) return false;
    return ACTION_WORDS_RE.test(text) || /```|`[^`]+`|\.[a-z0-9]{1,5}\b/i.test(text);
  }

  function shouldThink(userText, toolCount = 0, isFollowUpStep = false) {
    const text = stripHostPrefix(userText);
    if (!text) return false;

    if (isFollowUpStep) {
      if (toolCount > 0) return true;
      return /\b(error|exception|failed|undefined|null|syntax|traceback|stack|mismatch|conflict|fix|broken|assert|linker|undefined reference|cannot find|compilation)\b/i.test(
        text
      );
    }

    if (isCasualOrSimpleQuestion(text)) return false;
    if (toolCount > 0) return true;
    return ACTION_WORDS_RE.test(text) || text.length >= 120;
  }

  // --- Safety confirmation modal (Allow once / Trust AI / Deny) ---
  const RISKY_TOOLS = new Set(["workspace_delete", "run_command", "run_file"]);

  function askPermission(toolName, detail) {
    if (window.__TRUST_AI__) return Promise.resolve("allow");
    return new Promise((resolve) => {
      const overlay = document.createElement("div");
      overlay.style.cssText = [
        "position:fixed",
        "inset:0",
        "z-index:100000",
        "background:rgba(0,0,0,0.62)",
        "display:flex",
        "align-items:center",
        "justify-content:center",
        "padding:16px",
      ].join(";");

      const card = document.createElement("div");
      card.style.cssText = [
        "width:min(460px,94vw)",
        "background:#262624",
        "border:1px solid #42413d",
        "border-top:3px solid #c08a70",
        "border-radius:14px",
        "padding:18px 20px",
        "color:#e8e6df",
        "font:14px/1.5 system-ui,-apple-system,sans-serif",
        "box-shadow:0 16px 40px rgba(0,0,0,0.55)",
      ].join(";");

      const title = document.createElement("div");
      title.textContent = `Allow ${toolName}?`;
      title.style.cssText = "font-size:16px;font-weight:600;color:#c08a70;margin-bottom:8px;";

      const pre = document.createElement("pre");
      pre.textContent = String(detail || "(no arguments)");
      pre.style.cssText = [
        "background:#1f1e1d",
        "border:1px solid #42413d",
        "border-radius:8px",
        "padding:10px",
        "margin:0 0 14px",
        "max-height:180px",
        "overflow:auto",
        "white-space:pre-wrap",
        "overflow-wrap:anywhere",
        "font:12.5px/1.4 ui-monospace,monospace",
        "color:#e8e6df",
      ].join(";");

      const row = document.createElement("div");
      row.style.cssText = "display:flex;flex-wrap:wrap;gap:8px;justify-content:flex-end;";

      const makeBtn = (label, style, val) => {
        const b = document.createElement("button");
        b.type = "button";
        b.textContent = label;
        b.style.cssText = style;
        b.onclick = () => {
          overlay.remove();
          resolve(val);
        };
        return b;
      };

      const baseBtn = "border-radius:9px;padding:7px 12px;font:500 13px/1 system-ui,sans-serif;cursor:pointer;";
      row.appendChild(
        makeBtn(
          "Deny",
          baseBtn + "background:#30302e;border:1px solid #42413d;color:#e8e6df;",
          "deny"
        )
      );
      row.appendChild(
        makeBtn(
          "Trust AI (skip prompts)",
          baseBtn + "background:#30302e;border:1px solid #c08a70;color:#c08a70;",
          "trust"
        )
      );
      row.appendChild(
        makeBtn(
          "Allow once",
          baseBtn + "background:#c08a70;border:1px solid #c08a70;color:#1f1e1d;",
          "allow"
        )
      );

      card.append(title, pre, row);
      overlay.appendChild(card);
      document.body.appendChild(overlay);
    });
  }

  // --- Per-turn disk checkpoints for Undo disk edits ---
  let currentTurnBackups = new Map();

  async function checkpointDiskFile(relPath) {
    const p = String(relPath || "").trim();
    if (!p || currentTurnBackups.has(p)) return;
    try {
      const existing = await invoke("fs_read", { path: p });
      currentTurnBackups.set(p, { existed: true, content: existing });
    } catch {
      currentTurnBackups.set(p, { existed: false, content: "" });
    }
  }

  function commitTurnBackups() {
    if (currentTurnBackups.size > 0) {
      window.__LAST_DISK_SNAPSHOT__ = Object.fromEntries(currentTurnBackups.entries());
    }
  }

  async function undoDiskEdits() {
    const snap = window.__LAST_DISK_SNAPSHOT__;
    if (!snap || typeof snap !== "object") {
      return { restored: 0, removed: 0, message: "No disk edits from the last turn to undo." };
    }
    let restored = 0;
    let removed = 0;
    for (const [path, entry] of Object.entries(snap)) {
      try {
        if (entry.existed) {
          await invoke("fs_write", { path, content: entry.content });
          restored++;
        } else {
          await invoke("fs_delete", { path });
          removed++;
        }
      } catch {
        // Continue restoring remaining files
      }
    }
    window.__LAST_DISK_SNAPSHOT__ = null;
    return {
      restored,
      removed,
      message: `Undid disk edits: ${restored} restored, ${removed} removed.`,
    };
  }


  // --- Procedural Wavefront .obj builder (valid v / vn / f output) ---
  function buildProceduralObj(primitives = []) {
    const out = ["# Generated by Code Helper (Wavefront OBJ)"];
    let vOff = 1;
    let nOff = 1;

    const addBox = (name, px, py, pz, sx, sy, sz) => {
      const hx = sx / 2, hy = sy / 2, hz = sz / 2;
      out.push(`o ${name}`);
      const verts = [
        [px - hx, py - hy, pz + hz], [px + hx, py - hy, pz + hz],
        [px + hx, py + hy, pz + hz], [px - hx, py + hy, pz + hz],
        [px - hx, py - hy, pz - hz], [px + hx, py - hy, pz - hz],
        [px + hx, py + hy, pz - hz], [px - hx, py + hy, pz - hz],
      ];
      for (const v of verts) out.push(`v ${v[0].toFixed(4)} ${v[1].toFixed(4)} ${v[2].toFixed(4)}`);
      const norms = [
        [0, 0, 1], [0, 0, -1], [0, 1, 0], [0, -1, 0], [1, 0, 0], [-1, 0, 0],
      ];
      for (const n of norms) out.push(`vn ${n[0]} ${n[1]} ${n[2]}`);
      const faces = [
        [[0, 1, 2, 3], 0], [[5, 4, 7, 6], 1], [[3, 2, 6, 7], 2],
        [[4, 5, 1, 0], 3], [[1, 5, 6, 2], 4], [[4, 0, 3, 7], 5],
      ];
      for (const [idx, ni] of faces) {
        const n = nOff + ni;
        out.push(`f ${idx.map((i) => `${vOff + i}//${n}`).join(" ")}`);
      }
      vOff += 8;
      nOff += 6;
    };

    const addPlane = (name, px, py, pz, sx, sz) => {
      const hx = sx / 2, hz = sz / 2;
      out.push(`o ${name}`);
      out.push(`v ${(px - hx).toFixed(4)} ${py.toFixed(4)} ${(pz + hz).toFixed(4)}`);
      out.push(`v ${(px + hx).toFixed(4)} ${py.toFixed(4)} ${(pz + hz).toFixed(4)}`);
      out.push(`v ${(px + hx).toFixed(4)} ${py.toFixed(4)} ${(pz - hz).toFixed(4)}`);
      out.push(`v ${(px - hx).toFixed(4)} ${py.toFixed(4)} ${(pz - hz).toFixed(4)}`);
      out.push("vn 0 1 0");
      out.push(`f ${vOff}//${nOff} ${vOff + 1}//${nOff} ${vOff + 2}//${nOff} ${vOff + 3}//${nOff}`);
      vOff += 4;
      nOff += 1;
    };

    const addCylinder = (name, px, py, pz, sx, sy, sz, segs = 16) => {
      const rx = sx / 2, ry = sy / 2, rz = sz / 2;
      out.push(`o ${name}`);
      const botStart = vOff;
      for (let i = 0; i < segs; i++) {
        const a = (i / segs) * Math.PI * 2;
        const cx = Math.cos(a), cz = Math.sin(a);
        out.push(`v ${(px + cx * rx).toFixed(4)} ${(py - ry).toFixed(4)} ${(pz + cz * rz).toFixed(4)}`);
        out.push(`v ${(px + cx * rx).toFixed(4)} ${(py + ry).toFixed(4)} ${(pz + cz * rz).toFixed(4)}`);
        const nl = Math.hypot(cx / Math.max(rx, 1e-4), cz / Math.max(rz, 1e-4)) || 1;
        out.push(`vn ${(cx / Math.max(rx, 1e-4) / nl).toFixed(4)} 0 ${(cz / Math.max(rz, 1e-4) / nl).toFixed(4)}`);
      }
      const botCenter = botStart + segs * 2;
      const topCenter = botCenter + 1;
      out.push(`v ${px.toFixed(4)} ${(py - ry).toFixed(4)} ${pz.toFixed(4)}`);
      out.push(`v ${px.toFixed(4)} ${(py + ry).toFixed(4)} ${pz.toFixed(4)}`);
      const nBot = nOff + segs;
      const nTop = nBot + 1;
      out.push("vn 0 -1 0");
      out.push("vn 0 1 0");
      for (let i = 0; i < segs; i++) {
        const j = (i + 1) % segs;
        const b0 = botStart + i * 2, t0 = b0 + 1;
        const b1 = botStart + j * 2, t1 = b1 + 1;
        const ni = nOff + i, nj = nOff + j;
        out.push(`f ${b0}//${ni} ${b1}//${nj} ${t1}//${nj} ${t0}//${ni}`);
        out.push(`f ${botCenter}//${nBot} ${b1}//${nBot} ${b0}//${nBot}`);
        out.push(`f ${topCenter}//${nTop} ${t0}//${nTop} ${t1}//${nTop}`);
      }
      vOff += segs * 2 + 2;
      nOff += segs + 2;
    };

    const addCone = (name, px, py, pz, sx, sy, sz, segs = 16) => {
      const rx = sx / 2, ry = sy / 2, rz = sz / 2;
      out.push(`o ${name}`);
      const ringStart = vOff;
      for (let i = 0; i < segs; i++) {
        const a = (i / segs) * Math.PI * 2;
        const cx = Math.cos(a), cz = Math.sin(a);
        out.push(`v ${(px + cx * rx).toFixed(4)} ${(py - ry).toFixed(4)} ${(pz + cz * rz).toFixed(4)}`);
        const ny = Math.max(rx, rz) / Math.max(sy, 1e-4);
        const len = Math.hypot(cx, ny, cz) || 1;
        out.push(`vn ${(cx / len).toFixed(4)} ${(ny / len).toFixed(4)} ${(cz / len).toFixed(4)}`);
      }
      const apex = ringStart + segs;
      const baseCenter = apex + 1;
      out.push(`v ${px.toFixed(4)} ${(py + ry).toFixed(4)} ${pz.toFixed(4)}`);
      out.push(`v ${px.toFixed(4)} ${(py - ry).toFixed(4)} ${pz.toFixed(4)}`);
      const nBase = nOff + segs;
      out.push("vn 0 -1 0");
      for (let i = 0; i < segs; i++) {
        const j = (i + 1) % segs;
        const v0 = ringStart + i, v1 = ringStart + j;
        const ni = nOff + i, nj = nOff + j;
        out.push(`f ${v0}//${ni} ${v1}//${nj} ${apex}//${ni}`);
        out.push(`f ${baseCenter}//${nBase} ${v1}//${nBase} ${v0}//${nBase}`);
      }
      vOff += segs + 2;
      nOff += segs + 1;
    };

    const addSphere = (name, px, py, pz, sx, sy, sz, stacks = 10, slices = 16) => {
      const rx = sx / 2, ry = sy / 2, rz = sz / 2;
      out.push(`o ${name}`);
      const base = vOff;
      for (let st = 0; st <= stacks; st++) {
        const phi = (st / stacks) * Math.PI;
        const y = Math.cos(phi), r = Math.sin(phi);
        for (let sl = 0; sl < slices; sl++) {
          const theta = (sl / slices) * Math.PI * 2;
          const x = r * Math.cos(theta), z = r * Math.sin(theta);
          out.push(`v ${(px + x * rx).toFixed(4)} ${(py + y * ry).toFixed(4)} ${(pz + z * rz).toFixed(4)}`);
          out.push(`vn ${x.toFixed(4)} ${y.toFixed(4)} ${z.toFixed(4)}`);
        }
      }
      for (let st = 0; st < stacks; st++) {
        for (let sl = 0; sl < slices; sl++) {
          const sl2 = (sl + 1) % slices;
          const a = base + st * slices + sl;
          const b = base + st * slices + sl2;
          const c = base + (st + 1) * slices + sl2;
          const d = base + (st + 1) * slices + sl;
          out.push(`f ${a}//${a - base + nOff} ${d}//${d - base + nOff} ${c}//${c - base + nOff} ${b}//${b - base + nOff}`);
        }
      }
      const total = (stacks + 1) * slices;
      vOff += total;
      nOff += total;
    };

    primitives.forEach((p, idx) => {
      const type = String(p?.type || p?.shape || "box").toLowerCase();
      const name = String(p?.name || `${type}_${idx + 1}`).replace(/\s+/g, "_");
      const [px = 0, py = 0, pz = 0] = Array.isArray(p?.position) ? p.position.map(Number) : [0, 0, 0];
      const [sx = 1, sy = 1, sz = 1] = Array.isArray(p?.scale) ? p.scale.map(Number) : [1, 1, 1];
      if (type === "sphere") addSphere(name, px, py, pz, sx, sy, sz);
      else if (type === "cylinder") addCylinder(name, px, py, pz, sx, sy, sz);
      else if (type === "cone") addCone(name, px, py, pz, sx, sy, sz);
      else if (type === "plane") addPlane(name, px, py, pz, sx, sz);
      else addBox(name, px, py, pz, sx, sy, sz);
    });

    return out.join("\n") + "\n";
  }

  function renderPixelArtDataUrl(palette, rows, scale = 8) {
    if (!Array.isArray(rows) || rows.length === 0) {
      throw new Error("rows must be a non-empty array of equal-length strings.");
    }
    const h = rows.length;
    const w = String(rows[0] || "").length;
    if (w === 0) throw new Error("rows[0] cannot be empty.");
    for (let y = 0; y < h; y++) {
      if (String(rows[y]).length !== w) {
        throw new Error(`Row ${y} has length ${String(rows[y]).length}, expected ${w}.`);
      }
    }
    const s = Math.max(1, Math.min(32, Math.floor(Number(scale) || 8)));
    const canvas = document.createElement("canvas");
    canvas.width = w * s;
    canvas.height = h * s;
    const ctx = canvas.getContext("2d");
    ctx.imageSmoothingEnabled = false;
    ctx.clearRect(0, 0, canvas.width, canvas.height);

    const pal = palette && typeof palette === "object" ? palette : {};
    for (let y = 0; y < h; y++) {
      const row = String(rows[y]);
      for (let x = 0; x < w; x++) {
        const ch = row[x];
        if (ch === "." || ch === " ") continue;
        const color = pal[ch];
        if (!color || color === "transparent") continue;
        ctx.fillStyle = String(color);
        ctx.fillRect(x * s, y * s, s, s);
      }
    }
    return { dataUrl: canvas.toDataURL("image/png"), width: canvas.width, height: canvas.height };
  }

  const ASSET_TOOL_NAMES = new Set([
    "generate_svg",
    "generate_pixel_art",
    "generate_3d_obj",
    "generate_image",
  ]);

  const ASSET_INTENT_RE =
    /\b(assets?|images?|img|svgs?|sprites?|pixels?|pixel[- ]?art|3d|objs?|mesh(?:es)?|textures?|icons?|logos?|art|tilesets?|models?|illustrations?)\b/i;

  function needsAssetTools(userText) {
    const text = stripHostPrefix(userText);
    if (!text) return false;
    return ASSET_INTENT_RE.test(text);
  }

  function normalizeParsedCall(obj, validToolNames) {
    if (!obj || typeof obj !== "object") return null;
    const fnObj = obj.function && typeof obj.function === "object" ? obj.function : obj;
    const name = typeof fnObj.name === "string" ? fnObj.name.trim() : "";
    if (!name || (validToolNames && !validToolNames.has(name))) return null;
    let args = fnObj.arguments ?? fnObj.parameters ?? fnObj.args ?? {};
    if (typeof args === "string") {
      try {
        args = JSON.parse(args);
      } catch {
        args = {};
      }
    }
    if (!args || typeof args !== "object" || Array.isArray(args)) args = {};
    return { function: { name, arguments: args } };
  }

  function parseTextToolCalls(content, validToolNames) {
    const raw = String(content || "");
    if (!raw.trim()) return [];
    const results = [];

    const pushFromParsed = (parsed) => {
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          const c = normalizeParsedCall(item, validToolNames);
          if (c) results.push(c);
        }
      } else {
        const c = normalizeParsedCall(parsed, validToolNames);
        if (c) results.push(c);
      }
    };

    // 1. <tool_call>{...}</tool_call> tags
    const tagRe = /<tool_call>\s*([\s\S]*?)\s*<\/tool_call>/gi;
    let m;
    while ((m = tagRe.exec(raw)) !== null) {
      try {
        pushFromParsed(JSON.parse(m[1]));
      } catch {
        // Ignore malformed tag JSON
      }
    }
    if (results.length > 0) return results;

    // 2. Fenced ```json / ```tool_call blocks
    const fenceRe = /```(?:json|tool_call)?\s*([\s\S]*?)```/gi;
    while ((m = fenceRe.exec(raw)) !== null) {
      const body = m[1].trim();
      if (!body.startsWith("{") && !body.startsWith("[")) continue;
      try {
        pushFromParsed(JSON.parse(body));
      } catch {
        // Ignore non-tool JSON blocks
      }
    }
    if (results.length > 0) return results;

    // 3. Bare JSON object or array covering the entire message
    const trimmed = raw.trim();
    if (
      (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
      (trimmed.startsWith("[") && trimmed.endsWith("]"))
    ) {
      try {
        pushFromParsed(JSON.parse(trimmed));
      } catch {
        // Not valid JSON
      }
    }
    return results;
  }

  function stripToolCallMarkup(content) {
    return String(content || "")
      .replace(/<tool_call>[\s\S]*?<\/tool_call>/gi, "")
      .trim();
  }

  // --- Native multi-language workspace tools (wired to src-tauri/src/tools.rs) ---
  function buildNativeTools(includeAssets = false) {
    if (!window.__TAURI__?.core?.invoke) return [];
    const str = { type: "string" };
    const num = { type: "number" };

    const allTools = [
      {
        name: "check_toolchains",
        description:
          "Check installed compilers/runtimes on PATH.",
        inputSchema: { type: "object", properties: {}, required: [] },
        execute: async () => invoke("check_toolchains"),
      },
      {
        name: "run_command",
        description:
          "Run a shell command in the workspace (default 30s timeout).",
        inputSchema: {
          type: "object",
          properties: {
            command: str,
            timeout_secs: num,
          },
          required: ["command"],
        },
        execute: async (input) => {
          const decision = await askPermission("run_command", input.command);
          if (decision === "deny") return "Denied by user. Ask the user or choose a safer alternative.";
          if (decision === "trust") {
            window.__TRUST_AI__ = true;
            window.__ON_TRUST_AI_CHANGE__?.(true);
          }
          return invoke("run_command", {
            command: input.command,
            timeoutSecs: input.timeout_secs ?? null,
          });
        },
      },
      {
        name: "run_file",
        description:
          "Compile (if needed) and run a workspace file (.py/.js/.rs/.c/.cpp/.java/.cs/.go/.ps1/.sh).",
        inputSchema: {
          type: "object",
          properties: {
            path: str,
            content: str,
            timeout_secs: num,
          },
          required: ["path"],
        },
        execute: async (input) => {
          const decision = await askPermission("run_file", `Run ${input.path}${input.content != null ? " (writing new content first)" : ""}`);
          if (decision === "deny") return "Denied by user. Ask the user or choose a safer alternative.";
          if (decision === "trust") {
            window.__TRUST_AI__ = true;
            window.__ON_TRUST_AI_CHANGE__?.(true);
          }
          if (input.content != null) await checkpointDiskFile(input.path);
          return invoke("run_file", {
            path: input.path,
            content: input.content ?? null,
            timeoutSecs: input.timeout_secs ?? null,
          });
        },
      },
      {
        name: "workspace_list",
        description:
          "List files in the disk workspace.",
        inputSchema: {
          type: "object",
          properties: { subdir: str },
          required: [],
        },
        execute: async (input) =>
          invoke("fs_list", { subdir: input?.subdir ?? null }),
      },
      {
        name: "workspace_read",
        description: "Read a file from the disk workspace.",
        inputSchema: {
          type: "object",
          properties: { path: str },
          required: ["path"],
        },
        execute: async (input) => invoke("fs_read", { path: input.path }),
      },
      {
        name: "workspace_write",
        description:
          "Create or overwrite a file in the disk workspace.",
        inputSchema: {
          type: "object",
          properties: { path: str, content: str },
          required: ["path", "content"],
        },
        execute: async (input) => {
          await checkpointDiskFile(input.path);
          return invoke("fs_write", { path: input.path, content: input.content });
        },
      },
      {
        name: "workspace_edit",
        description:
          "Replace a unique text snippet inside a disk workspace file.",
        inputSchema: {
          type: "object",
          properties: { path: str, old_text: str, new_text: str },
          required: ["path", "old_text", "new_text"],
        },
        execute: async (input) => {
          await checkpointDiskFile(input.path);
          return invoke("fs_edit", {
            path: input.path,
            oldText: input.old_text,
            newText: input.new_text,
          });
        },
      },
      {
        name: "workspace_delete",
        description:
          "Delete a file or folder in the disk workspace.",
        inputSchema: {
          type: "object",
          properties: { path: str },
          required: ["path"],
        },
        execute: async (input) => {
          const decision = await askPermission("workspace_delete", `Delete ${input.path}`);
          if (decision === "deny") return "Denied by user. Ask the user or choose a safer alternative.";
          if (decision === "trust") {
            window.__TRUST_AI__ = true;
            window.__ON_TRUST_AI_CHANGE__?.(true);
          }
          await checkpointDiskFile(input.path);
          return invoke("fs_delete", { path: input.path });
        },
      },
      {
        name: "workspace_search",
        description:
          "Search text across files in the disk workspace.",
        inputSchema: {
          type: "object",
          properties: { query: str, max_results: num },
          required: ["query"],
        },
        execute: async (input) =>
          invoke("fs_search", {
            query: input.query,
            maxResults: input.max_results ?? null,
          }),
      },
      {
        name: "generate_svg",
        description:
          "Create a clean vector SVG asset (icons, logos, UI graphics, illustrations). Saves to both the in-browser preview files and the local disk workspace.",
        inputSchema: {
          type: "object",
          properties: {
            path: str,
            svg: str,
          },
          required: ["path", "svg"],
        },
        execute: async (input) => {
          const path = String(input?.path || "").trim();
          const svg = String(input?.svg || "").trim();
          if (!path) return "Error: path is required.";
          if (!svg.startsWith("<svg") || !svg.includes("</svg>")) {
            return "Error: svg markup must start with <svg and close with </svg>.";
          }
          window.__CODE_AGENT_SAVE_FILE__?.(path, svg);
          if (window.__TAURI__?.core?.invoke) {
            await checkpointDiskFile(path);
            await invoke("fs_write", { path, content: svg });
          }
          return `Saved SVG asset to ${path} (${svg.length} chars).`;
        },
      },
      {
        name: "generate_pixel_art",
        description:
          "Generate a crisp pixelated PNG sprite/tileset from a character grid and hex palette ('.' = transparent). Saves a real .png to the disk workspace and stores a data URL preview reference for web apps.",
        inputSchema: {
          type: "object",
          properties: {
            path: str,
            palette: { type: "object", description: "Map of single character to hex color, e.g. { '#': '#222222', 'r': '#e63946' }" },
            rows: { type: "array", items: { type: "string" }, description: "Equal-length strings representing pixel rows" },
            scale: num,
          },
          required: ["path", "palette", "rows"],
        },
        execute: async (input) => {
          const path = String(input?.path || "").trim();
          if (!path) return "Error: path is required.";
          const { dataUrl, width, height } = renderPixelArtDataUrl(
            input.palette,
            input.rows,
            input.scale ?? 8
          );
          const b64 = dataUrl.split(",")[1] || "";
          window.__CODE_AGENT_SAVE_FILE__?.(path, dataUrl);
          if (window.__TAURI__?.core?.invoke) {
            await invoke("fs_write_binary", { path, base64Data: b64 });
          }
          return `Saved pixel art PNG to ${path} (${width}x${height}px). Data URL stored for web preview.`;
        },
      },
      {
        name: "generate_3d_obj",
        description:
          "Generate a valid Wavefront .obj 3D mesh file with vertices (v), normals (vn), and faces (f) that opens directly in Blender, Unity, Godot, Three.js, and Windows 3D Viewer. Pass either a `primitives` array (box, sphere, cylinder, cone, plane with position [x,y,z], scale [x,y,z], name) or raw `obj` text.",
        inputSchema: {
          type: "object",
          properties: {
            path: str,
            primitives: {
              type: "array",
              items: {
                type: "object",
                properties: {
                  type: { type: "string", enum: ["box", "sphere", "cylinder", "cone", "plane"] },
                  name: str,
                  position: { type: "array", items: { type: "number" } },
                  scale: { type: "array", items: { type: "number" } },
                },
              },
            },
            obj: str,
          },
          required: ["path"],
        },
        execute: async (input) => {
          const path = String(input?.path || "").trim();
          if (!path) return "Error: path is required.";
          let objText = typeof input?.obj === "string" ? input.obj.trim() : "";
          if (!objText) {
            if (!Array.isArray(input?.primitives) || input.primitives.length === 0) {
              return "Error: provide either a non-empty primitives array or raw obj text.";
            }
            objText = buildProceduralObj(input.primitives);
          }
          window.__CODE_AGENT_SAVE_FILE__?.(path, objText);
          if (window.__TAURI__?.core?.invoke) {
            await checkpointDiskFile(path);
            await invoke("fs_write", { path, content: objText });
          }
          const lines = objText.split(/\r?\n/).length;
          return `Saved 3D OBJ mesh to ${path} (${lines} lines).`;
        },
      },
      {
        name: "generate_image",
        description:
          "Optional local Stable Diffusion image generator (requires Image API URL configured in Settings, e.g. http://127.0.0.1:7860). If unconfigured, returns a hint to use generate_svg or generate_pixel_art instead.",
        inputSchema: {
          type: "object",
          properties: {
            path: str,
            prompt: str,
            width: num,
            height: num,
            negative_prompt: str,
          },
          required: ["path", "prompt"],
        },
        execute: async (input) =>
          invoke("generate_image", {
            apiUrl: window.__IMAGE_API_URL__ || "",
            prompt: String(input?.prompt || ""),
            path: String(input?.path || ""),
            width: input?.width ?? null,
            height: input?.height ?? null,
            negativePrompt: input?.negative_prompt ?? null,
          }),
      },
    ];
    return includeAssets
      ? allTools
      : allTools.filter((t) => !ASSET_TOOL_NAMES.has(t.name));
  }

  const MULTILANG_CORE_NOTE = [
    "Tools: use workspace_write / workspace_edit / workspace_read / workspace_list / workspace_delete / workspace_search / run_file / run_command / check_toolchains for disk projects; use write_file / edit_file / read_file / list_files / check_preview / run_js for HTML/CSS/JS live preview.",
  ].join("\n");

  const MULTILANG_SYSTEM_NOTE = [
    "Multi-language native workspace & asset tools are available in addition to the browser-preview tools:",
    "- Use `list_files`, `read_file`, `write_file`, `edit_file`, `run_js`, and `check_preview` for browser HTML/CSS/JS web apps.",
    "- Use `workspace_list`, `workspace_read`, `workspace_write`, `workspace_edit`, `workspace_delete`, `workspace_search`, `run_file`, and `run_command` to write, compile, and run Python, Java, Rust, C, C++, C#, Go, JS (Node), PowerShell, or shell projects on disk.",
    "- Use `generate_svg` (vector icons/logos), `generate_pixel_art` (crisp PNG sprites), `generate_3d_obj` (Wavefront .obj 3D models), and `generate_image` (only if local Image API URL is configured in Settings).",
    "- Call `check_toolchains` first if you are unsure which compilers or runtimes are installed locally.",
  ].join("\n");

  // --- Feature 2: Broader rolling project memory (file tree + rolling summary) ---
  function getConversationKey() {
    try {
      return String(
        window.__ACTIVE_CHAT_ID__ ??
          localStorage.getItem("activeChatId") ??
          "default"
      );
    } catch {
      return "default";
    }
  }

  function loadRollingSummary(convoKey) {
    try {
      const all = JSON.parse(localStorage.getItem(SUMMARY_STORAGE_KEY) || "{}");
      return typeof all[convoKey] === "string" ? all[convoKey] : "";
    } catch {
      return "";
    }
  }

  function saveRollingSummary(convoKey, summary) {
    try {
      const all = JSON.parse(localStorage.getItem(SUMMARY_STORAGE_KEY) || "{}");
      all[convoKey] = summary.slice(0, MAX_SUMMARY_CHARS);
      localStorage.setItem(SUMMARY_STORAGE_KEY, JSON.stringify(all));
    } catch {
      // Ignore storage quota errors
    }
  }

  function buildFileTreeSummary() {
    try {
      if (typeof window.__CODE_AGENT_FILES__ === "function") {
        const fileObj = window.__CODE_AGENT_FILES__() || {};
        const entries = Object.entries(fileObj);
        if (entries.length === 0) return "";

        const lines = entries.slice(0, 60).map(([path, content]) => {
          const text = typeof content === "string" ? content : "";
          const count = text ? text.split(/\r?\n/).length : 0;
          return `- ${path} (${count} lines)`;
        });
        if (entries.length > 60) {
          lines.push(`- ... (${entries.length - 60} more files)`);
        }
        return `In-browser preview files:\n${lines.join("\n")}`;
      }
      return "";
    } catch {
      return "";
    }
  }

  function compressOldMessages(existingSummary, droppedMessages) {
    const snippets = [];
    for (const m of droppedMessages) {
      if (!m || m.role === "system") continue;
      const content =
        typeof m.content === "string"
          ? m.content.replace(/\s+/g, " ").trim()
          : "";
      if (!content) continue;
      const label =
        m.role === "user"
          ? "User"
          : m.role === "tool"
          ? "Tool"
          : "Assistant";
      const clipped = content.length > 160 ? `${content.slice(0, 157)}...` : content;
      snippets.push(`${label}: ${clipped}`);
    }
    if (snippets.length === 0) return existingSummary;

    const merged = [existingSummary, snippets.join(" | ")]
      .filter(Boolean)
      .join("\n");

    return merged.length > MAX_SUMMARY_CHARS
      ? merged.slice(merged.length - MAX_SUMMARY_CHARS)
      : merged;
  }

  function applyRollingMemory(messages, fileTreeText, convoKey, hasNativeTools, includeAssets = false) {
    const systemMsgs = [];
    const nonSystem = [];

    for (const msg of messages) {
      if (msg?.role === "system") {
        systemMsgs.push({ ...msg });
      } else {
        nonSystem.push(msg);
      }
    }

    let summary = loadRollingSummary(convoKey);
    let recent = nonSystem;

    if (nonSystem.length > RECENT_WINDOW_MESSAGES) {
      const cut = nonSystem.length - RECENT_WINDOW_MESSAGES;
      const dropped = nonSystem.slice(0, cut);
      recent = nonSystem.slice(cut);
      summary = compressOldMessages(summary, dropped);
      saveRollingSummary(convoKey, summary);
    }

    const baseSystemContent = systemMsgs
      .map((m) => (typeof m.content === "string" ? m.content : ""))
      .filter(Boolean)
      .join("\n\n");

    const extras = [];
    if (hasNativeTools) extras.push(includeAssets ? MULTILANG_SYSTEM_NOTE : MULTILANG_CORE_NOTE);
    if (fileTreeText) extras.push(fileTreeText);
    if (summary) extras.push(`Rolling conversation summary:\n${summary}`);

    const combinedSystem = [CODE_HELPER_IDENTITY, baseSystemContent, ...extras]
      .filter(Boolean)
      .join("\n\n");

    const out = [];
    if (combinedSystem) {
      out.push({ role: "system", content: combinedSystem });
    }
    out.push(...recent);
    return out;
  }

  function normalizeMessages(rawMessages) {
    return (rawMessages || []).map((m) => {
      const clean = { role: m.role, content: m.content ?? "" };
      if (Array.isArray(m.tool_calls) && m.tool_calls.length > 0) {
        clean.tool_calls = m.tool_calls;
      }
      if (m.name) clean.name = m.name;
      return clean;
    });
  }

  function toOllamaTools(tools) {
    if (!Array.isArray(tools) || tools.length === 0) return null;
    return tools.map((t) => {
      if (t?.type === "function" && t?.function) return t;
      return {
        type: "function",
        function: {
          name: t.name,
          description: t.description || "",
          parameters: t.inputSchema || { type: "object", properties: {} },
        },
      };
    });
  }

  async function stopChat() {
    try {
      await invoke("stop");
    } catch {
      // Ignore if no request is active
    }
  }

  // --- Main localSample matching index.html: sample(messages, { signal, tools, onText }) ---
  async function localSample(inputMessages = [], opts = {}) {
    await startSetup();

    const { signal = null, tools = [], onText = null, onThinking = null, options = {} } = opts;
    currentTurnBackups = new Map();

    let messages = normalizeMessages(inputMessages);
    const initialUserMsg = [...messages].reverse().find((m) => m.role === "user");
    const initialUserText =
      typeof initialUserMsg?.content === "string" ? initialUserMsg.content : "";
    const includeAssets = needsAssetTools(initialUserText);

    // Combine host browser-sandbox tools + lean native tools (add asset tools only when asked)
    const toolArray = Array.isArray(tools) ? [...tools] : [];
    const hasTools = toolArray.length > 0;
    let hasNativeTools = false;
    if (hasTools && window.__TAURI__?.core?.invoke) {
      const existingNames = new Set(toolArray.map((t) => t?.name));
      for (const nt of buildNativeTools(includeAssets)) {
        if (!existingNames.has(nt.name)) {
          toolArray.push(nt);
          existingNames.add(nt.name);
        }
      }
      hasNativeTools = true;
    }

    const toolMap = Object.create(null);
    for (const t of toolArray) {
      if (t?.name) toolMap[t.name] = t;
    }
    const ollamaTools = toOllamaTools(toolArray);

    const convoKey = getConversationKey();
    let fileTreeText = buildFileTreeSummary();
    if (window.__TAURI__?.core?.invoke) {
      try {
        const diskFiles = await invoke("fs_list", { subdir: null });
        if (Array.isArray(diskFiles) && diskFiles.length > 0) {
          const shown = diskFiles.slice(0, 40).map((f) => `- ${f}`);
          if (diskFiles.length > 40) shown.push(`- ... (${diskFiles.length - 40} more files)`);
          const diskSection = `Disk workspace files:\n${shown.join("\n")}`;
          fileTreeText = [fileTreeText, diskSection].filter(Boolean).join("\n\n");
        }
      } catch {
        // Ignore if workspace is empty or inaccessible
      }
    }

    let accumulatedText = "";
    let liveThinking = "";
    const onAbort = () => {
      stopChat();
    };
    if (signal) {
      if (signal.aborted) {
        const err = new Error("Stopped by user.");
        err.name = "AbortError";
        throw err;
      }
      signal.addEventListener("abort", onAbort, { once: true });
    }

    const unlistenChunk = await listen("chunk", (event) => {
      const delta = event?.payload?.content;
      if (delta) {
        accumulatedText += delta;
        if (typeof onText === "function") {
          onText({ text: accumulatedText, thinking: liveThinking });
        }
      }
    });

    const unlistenThinking = await listen("thinking_chunk", (event) => {
      const delta = event?.payload?.content;
      if (delta) {
        liveThinking += delta;
        if (typeof onThinking === "function") {
          onThinking({ thinking: liveThinking });
        }
        if (typeof onText === "function") {
          onText({ text: accumulatedText, thinking: liveThinking });
        }
      }
    });

    try {
      let lastReply = { role: "assistant", content: "", thinking: "", tool_calls: [] };
      let nudged = false;
      const validToolNames = new Set(Object.keys(toolMap));

      for (let step = 0; step < MAX_TOOL_STEPS; step++) {
        if (signal?.aborted) {
          const err = new Error("Stopped by user.");
          err.name = "AbortError";
          err.text = accumulatedText;
          throw err;
        }

        const isFollowUp = step > 0;
        const latestMsg = [...messages]
          .reverse()
          .find((m) => m.role === (isFollowUp ? "tool" : "user"));
        const promptText =
          typeof latestMsg?.content === "string" ? latestMsg.content : "";

        const think = shouldThink(promptText, toolArray.length, isFollowUp);
        const windowedMessages = applyRollingMemory(
          messages,
          fileTreeText,
          convoKey,
          hasNativeTools,
          includeAssets
        );

        if (step > 0 && accumulatedText && !accumulatedText.endsWith("\n")) {
          accumulatedText += "\n\n";
        }

        lastReply = await invoke("chat", {
          messages: windowedMessages,
          tools: ollamaTools,
          think,
          model: window.__SELECTED_MODEL__ || null,
          options: { num_ctx: 8192, ...options },
        });

        // Strip `thinking` before pushing assistant reply back into messages
        const assistantEntry = {
          role: lastReply.role || "assistant",
          content: lastReply.content || "",
        };
        if (Array.isArray(lastReply.tool_calls) && lastReply.tool_calls.length > 0) {
          assistantEntry.tool_calls = lastReply.tool_calls;
        }
        messages.push(assistantEntry);

        let calls = Array.isArray(lastReply.tool_calls) ? lastReply.tool_calls : [];
        if (calls.length === 0 && hasTools && lastReply.content) {
          const parsedCalls = parseTextToolCalls(lastReply.content, validToolNames);
          if (parsedCalls.length > 0) {
            calls = parsedCalls;
            assistantEntry.tool_calls = parsedCalls;
            const cleaned = stripToolCallMarkup(lastReply.content);
            if (!cleaned) {
              accumulatedText = "";
              if (typeof onText === "function") {
                onText({ text: "", thinking: liveThinking, reset: true });
              }
            }
          }
        }
        if (calls.length === 0) {
          if (
            !nudged &&
            hasTools &&
            step === 0 &&
            looksLikeActionRequest(initialUserText)
          ) {
            nudged = true;
            accumulatedText = "";
            liveThinking = "";
            if (typeof onText === "function") {
              onText({ text: "", thinking: "", reset: true });
            }
            messages.push({
              role: "user",
              content:
                "You did not call any tool. Call workspace_write or workspace_edit right now to create or update the actual files. Do not explain first.",
            });
            continue;
          }
          if (!accumulatedText && lastReply.content) {
            accumulatedText = lastReply.content;
            if (typeof onText === "function") onText({ text: accumulatedText, thinking: liveThinking });
          }
          break;
        }

        for (const call of calls) {
          if (signal?.aborted) {
            const err = new Error("Stopped by user.");
            err.name = "AbortError";
            err.text = accumulatedText;
            throw err;
          }

          const fnName = call?.function?.name || call?.name;
          let fnArgs = call?.function?.arguments ?? call?.arguments ?? {};
          if (typeof fnArgs === "string") {
            try {
              fnArgs = JSON.parse(fnArgs);
            } catch {
              fnArgs = {};
            }
          }

          const handler = toolMap[fnName];
          let result;
          try {
            if (handler && typeof handler.execute === "function") {
              result = await handler.execute(fnArgs);
            } else {
              result = `Error: Unknown tool "${fnName}"`;
            }
          } catch (err) {
            if (signal?.aborted) {
              const abortErr = new Error("Stopped by user.");
              abortErr.name = "AbortError";
              abortErr.text = accumulatedText;
              throw abortErr;
            }
            result = `Error: ${err?.message || String(err)}`;
          }

          messages.push({
            role: "tool",
            name: fnName,
            content:
              typeof result === "string" ? result : JSON.stringify(result),
          });
        }
      }

      const finalText = accumulatedText || lastReply.content || "";
      return {
        text: finalText,
        role: lastReply.role || "assistant",
        content: lastReply.content || "",
        thinking: lastReply.thinking || "",
        tool_calls: lastReply.tool_calls || [],
      };
    } catch (err) {
      if (err && typeof err === "object" && err.text == null) {
        err.text = accumulatedText;
      }
      throw err;
    } finally {
      commitTurnBackups();
      unlistenChunk();
      unlistenThinking();
      if (signal) signal.removeEventListener("abort", onAbort);
    }
  }

  window.codeHelper = window.codeHelper || {};
  window.codeHelper.use = async () => localSample;
  async function notifyDone(title, body) {
    const t = String(title || "Code Agent");
    const b = String(body || "I have finished the work.");
    if (window.__TAURI__?.core?.invoke) {
      try {
        await invoke("notify_done", { title: t, body: b });
        return;
      } catch {
        // Fall through silently
      }
    }
    if (typeof Notification !== "undefined") {
      try {
        if (Notification.permission === "granted") {
          new Notification(t, { body: b });
        } else if (Notification.permission !== "denied") {
          const perm = await Notification.requestPermission();
          if (perm === "granted") new Notification(t, { body: b });
        }
      } catch {
        // Ignore notification errors
      }
    }
  }

  window.ollama = window.ollama || {};
  window.ollama.notify = notifyDone;

  window.codeAgent = {
    setup: startSetup,
    stop: stopChat,
    notify: notifyDone,
    undoDiskEdits,
    shouldThink,
    needsAssetTools,
    parseTextToolCalls,
    localSample,
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => {
      ensureBanner();
      startSetup().catch(() => {});
    });
  } else {
    ensureBanner();
    startSetup().catch(() => {});
  }
})();
