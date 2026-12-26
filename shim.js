// Stands in for the claude.ai AI connection, using your local model.
async function localSample(input, { onText, signal, tools = [] } = {}) {
  const messages = input.map(m => ({ ...m }));
  const defs = tools.map(t => ({ type: "function", function: { name: t.name, description: t.description, parameters: t.inputSchema } }));
  let text = "";
  const stop = () => ollama.stop();
  signal?.addEventListener("abort", stop);
  try {
    for (let step = 0; step < 15 && !signal?.aborted; step++) {
      let live = "";
      const reply = await ollama.chat({ messages, tools: defs }, chunk => { live += chunk; onText?.({ text: text + live }); });
      text += reply.content;
      messages.push({
        role: reply.role,
        content: reply.content,
        ...(reply.tool_calls?.length ? { tool_calls: reply.tool_calls } : {})
      });
      if (!reply.tool_calls.length) break;
      text += reply.content ? "\n\n" : "";
      for (const call of reply.tool_calls) {
        const { name, arguments: args } = call.function;
        let result;
        try {
          const tool = tools.find(t => t.name === name);
          result = String(await tool.execute(args));
        } catch (err) { result = "Error: " + err.message; }
        messages.push({ role: "tool", tool_name: name, content: result });
      }
    }
    return { text: text.trim() };
  } catch (err) {
    throw Object.assign(new Error(err.message), { text });
  } finally { signal?.removeEventListener("abort", stop); }
}
window.claude = { use: async () => localSample };

// Shows setup progress. Click it to retry after a problem.
const banner = document.createElement("button");
banner.style.cssText = "position:fixed;top:8px;left:50%;transform:translateX(-50%);z-index:20;display:none";
document.body.append(banner);
const onStatus = text => { banner.textContent = text; banner.style.display = text ? "block" : "none"; };
let listening = false;
const setup = () => { ollama.setup(listening ? () => {} : onStatus); listening = true; };
banner.onclick = () => { if (banner.textContent.startsWith("Setup problem")) setup(); };
setup();
