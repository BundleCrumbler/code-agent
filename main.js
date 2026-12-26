const { app, BrowserWindow, ipcMain, dialog } = require("electron");
const engine = require("./engine");
const { autoUpdater } = require("electron-updater");
const path = require("path");
const MODEL = engine.MODEL;
let controller, win;
const ready = () => engine.ready(path.join(app.getPath("userData"), "ollama"),
  text => { if (win && !win.isDestroyed()) win.webContents.send("status", text); },
  async message => (await dialog.showMessageBox(win, { type: "question", message, buttons: ["Download", "Not now"], cancelId: 1 })).response === 0);
ipcMain.on("setup", () => ready().catch(() => {}));

ipcMain.on("stop", () => controller?.abort());
ipcMain.handle("chat", async (event, { messages, tools }) => {
  const base = await ready();
  controller = new AbortController();
  const res = await fetch(base + "/api/chat", {
    method: "POST", signal: controller.signal,
    body: JSON.stringify({ model: MODEL, messages, tools, stream: true, options: { num_ctx: 16384 } })
  });
  if (!res.ok) throw new Error(await res.text());
  const msg = { role: "assistant", content: "", thinking: "", tool_calls: [] };
  const decoder = new TextDecoder();
  let buffer = "";
  for await (const part of res.body) {
    buffer += decoder.decode(part, { stream: true });
    const lines = buffer.split("\n");
    buffer = lines.pop();
    for (const line of lines.filter(Boolean)) {
      const data = JSON.parse(line);
      if (data.error) throw new Error(data.error);
      const m = data.message || {};
      msg.content += m.content || "";
      msg.thinking += m.thinking || "";
      msg.tool_calls.push(...(m.tool_calls || []));
      if (m.content) event.sender.send("chunk", m.content);
    }
  }
  return msg;
});

if (!app.requestSingleInstanceLock()) app.quit();
else app.whenReady().then(() => {
  win = new BrowserWindow({ width: 1300, height: 850, autoHideMenuBar: true,
    webPreferences: { preload: path.join(__dirname, "preload.js") } });
  win.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  win.webContents.on("will-navigate", e => e.preventDefault());
  win.loadFile("index.html");
  // Downloads new releases in the background and installs them when you close the app.
  autoUpdater.on("error", err => console.error(err));
  if (app.isPackaged) autoUpdater.checkForUpdatesAndNotify().catch(() => {});
});
app.on("will-quit", () => engine.quit());
app.on("window-all-closed", () => app.quit());
