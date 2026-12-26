Run the app. On first launch it offers to download Ollama and the model (about 8.3 GB).
If Ollama is already running, the app uses it.
Change model: set the OLLAMA_MODEL environment variable.

Build from source (needs Node.js):
  npm install --save-dev electron electron-builder
  npm run dist
