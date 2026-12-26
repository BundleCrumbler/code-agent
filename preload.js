const { contextBridge, ipcRenderer } = require("electron");
contextBridge.exposeInMainWorld("ollama", {
  chat: async (body, onChunk) => {
    const listen = (_, text) => onChunk(text);
    ipcRenderer.on("chunk", listen);
    try { return await ipcRenderer.invoke("chat", body); }
    finally { ipcRenderer.off("chunk", listen); }
  },
  stop: () => ipcRenderer.send("stop"),
  setup: onStatus => { ipcRenderer.on("status", (_, text) => onStatus(text)); ipcRenderer.send("setup"); }
});
