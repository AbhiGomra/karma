# KARMA

A fast, lightweight, **native Rust** Windows desktop AI computer-use agent with click-through visual overlays, exact Windows UI Automation, global double-`Esc` emergency stop, and a built-in **MCP Server** (13 native tools).

> Built with pure Win32 / Direct2D / DirectWrite / DXGI / UIAutomation — no Electron, no WebView bloat, tiny RAM footprint.

## Features
- **Fast Screen Capture** (`src/engine/capture.rs`) — Hardware **DXGI Desktop Duplication** (`~11 ms` on 2560×1600) with automatic blank-frame detection and GDI `BitBlt` fallback.
- **Click-Through Visual Overlay** (`src/engine/overlay.rs`) — Always-on-top, anti-aliased Direct2D/DirectWrite highlight boxes, glowing circles, arrows, and pill labels.
- **Exact UI Automation** (`src/engine/uia.rs`) — Native `IUIAutomation` scanner returning real bounding boxes and normalized coordinates for buttons, tabs, menus, links, and edit fields.
- **Smooth Native Input Control** (`src/engine/input.rs`) — `SendInput` eased cursor movement, click, double-click, right-click, drag, scroll, Unicode typing, and hotkey chords.
- **Safety First** (`src/engine/killswitch.rs`, `src/engine/safety.rs`) — Global `WH_KEYBOARD_LL` double-`Esc` (`1000 ms`) kill switch + native topmost confirmation dialog before risky/destructive actions.
- **Minimal Top-Center Floating Bar** (`src/engine/pill.rs`) — Draggable frosted dark capsule with original **KARMA** emblem, inline command input (`Ctrl+D`), animated voice waveform, `Stop`, and `×`.
- **13-Tool MCP Server** (`src/engine/mcp.rs`) — Works out of the box with MCP clients (zero extra API key required).
- **Multi-Brain Standalone Mode** (`src/engine/brain.rs`, `src/engine/agent.rs`, `src/engine/voice.rs`) — Supports free local offline **Ollama** vision models and **Google Gemini API** (vision + 16 kHz PCM voice input with VAD).

## Quick Start

### Build from source (Windows)
Requires Rust (MSVC toolchain) and Visual Studio C++ Build Tools.
```powershell
cargo build --release
```

### 1. MCP Server Mode (Recommended)
Add to your MCP config (`mcp_config.json`):
```json
{
  "mcpServers": {
    "karma": {
      "command": "d:\\new one\\target\\release\\karma.exe",
      "args": ["--mcp"]
    }
  }
}
```

### 2. Local Offline Mode (Ollama — Free)
```powershell
ollama pull qwen2.5vl
.\target\release\karma.exe --task "Highlight the Start button" --provider ollama
```

### 3. Gemini API Mode (Vision + Voice)
```powershell
$env:GEMINI_API_KEY="YOUR_KEY"
.\target\release\karma.exe --bar
# or direct voice command:
.\target\release\karma.exe --voice
```

## License
[MIT](LICENSE)
