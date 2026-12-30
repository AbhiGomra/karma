use std::io::{self, BufRead, Write};

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Value};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F4, VK_HOME,
    VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

use crate::engine::brain::{GeminiBrain, KarmaAction};
use crate::engine::capture::{capture_gdi_fallback, is_frame_black, DxgiCapturer};
use crate::engine::input::{InputController, MouseButton};
use crate::engine::killswitch::KillSwitch;
use crate::engine::overlay::{Annotation, OverlayHandle, Rgba};
use crate::engine::pill::{PillHandle, PillState};
use crate::engine::safety;
use crate::engine::uia;

struct McpRuntime {
    capturer: Option<DxgiCapturer>,
    overlay: OverlayHandle,
    killswitch: KillSwitch,
    input: InputController,
    pill: PillHandle,
}

impl McpRuntime {
    fn new() -> Result<Self> {
        let killswitch = KillSwitch::spawn()?;
        let input = InputController::new(killswitch.abort_flag());
        let overlay = OverlayHandle::spawn()?;
        let pill = PillHandle::spawn(PillState::Idle)?;
        Ok(Self {
            capturer: None,
            overlay,
            killswitch,
            input,
            pill,
        })
    }

    fn to_px_x(&self, nx: f32) -> f32 {
        (nx.clamp(0.0, 1000.0) / 1000.0) * self.overlay.width as f32
    }

    fn to_px_y(&self, ny: f32) -> f32 {
        (ny.clamp(0.0, 1000.0) / 1000.0) * self.overlay.height as f32
    }

    fn ensure_capturer(&mut self) -> Result<&mut DxgiCapturer> {
        if self.capturer.is_none() {
            self.capturer = Some(DxgiCapturer::new()?);
        }
        self.capturer
            .as_mut()
            .ok_or_else(|| anyhow!("DXGI capturer unavailable"))
    }
}

/// Runs KARMA as an official stdio MCP server (JSON-RPC 2.0) for Antigravity.
pub fn run_mcp_server() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut runtime: Option<McpRuntime> = None;

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(err) => {
                eprintln!("[karma-mcp] stdin error: {}", err);
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                write_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("Parse error: {}", err) }
                    }),
                )?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no id and expect no response.
        if id.is_none() {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "karma",
                        "version": "0.6.0"
                    }
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": mcp_tool_definitions() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match handle_tool_call(&mut runtime, name, &args) {
                    Ok(result) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": format!("Error: {}", err) }]
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {}", method) }
            }),
        };

        write_json(&mut out, &response)?;
    }

    if let Some(rt) = runtime {
        let _ = rt.overlay.clear();
        rt.overlay.close();
        rt.pill.close();
        rt.killswitch.close();
    }
    Ok(())
}

fn write_json(out: &mut impl Write, val: &Value) -> Result<()> {
    serde_json::to_writer(&mut *out, val)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn get_f32(args: &Value, key: &str, default: f32) -> f32 {
    args.get(key)
        .and_then(|v| v.as_f64())
        .map(|v| v as f32)
        .unwrap_or(default)
}

fn get_str(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn get_opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn handle_tool_call(
    runtime_slot: &mut Option<McpRuntime>,
    name: &str,
    args: &Value,
) -> Result<Value> {
    if runtime_slot.is_none() {
        *runtime_slot = Some(McpRuntime::new()?);
    }
    let rt = runtime_slot.as_mut().unwrap();

    if rt.killswitch.is_triggered() && name != "karma_status" && name != "karma_reset_stop" {
        let _ = rt.pill.set_state(PillState::Stopped);
        return Err(anyhow!(
            "Emergency stop active (double-Esc). Call karma_reset_stop to resume."
        ));
    }

    match name {
        "karma_status" => {
            let (cx, cy) = rt.input.cursor_pos().unwrap_or((0, 0));
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!(
                        "screen={}x{} cursor=({},{}) stopped={}",
                        rt.overlay.width,
                        rt.overlay.height,
                        cx,
                        cy,
                        rt.killswitch.is_triggered()
                    )
                }]
            }))
        }
        "karma_reset_stop" => {
            rt.killswitch.reset();
            let _ = rt.pill.set_state(PillState::Idle);
            Ok(text_result("Kill switch reset. KARMA is ready."))
        }
        "karma_capture_screen" => {
            let _ = rt.pill.set_state(PillState::Acting);
            let mut frame = None;
            if let Ok(cap) = rt.ensure_capturer() {
                for _ in 0..4 {
                    if let Ok(Some(f)) = cap.capture_frame(100) {
                        if !is_frame_black(&f) {
                            frame = Some(f);
                            break;
                        }
                    }
                }
            }
            let frame = match frame {
                Some(f) => f,
                None => capture_gdi_fallback()?,
            };
            let jpeg = GeminiBrain::encode_frame_jpeg(&frame)?;
            let b64 = BASE64.encode(jpeg);
            Ok(json!({
                "content": [
                    {
                        "type": "text",
                        "text": format!("Captured {}x{} desktop (use 0..1000 normalized coords).", frame.width, frame.height)
                    },
                    {
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/jpeg"
                    }
                ]
            }))
        }
        "karma_highlight" => {
            let x = rt.to_px_x(get_f32(args, "x", 100.0));
            let y = rt.to_px_y(get_f32(args, "y", 100.0));
            let width = rt.to_px_x(get_f32(args, "width", 180.0));
            let height = rt.to_px_y(get_f32(args, "height", 90.0));
            let label = get_opt_str(args, "label");
            rt.overlay.set_annotations(vec![Annotation::HighlightBox {
                x,
                y,
                width,
                height,
                color: Rgba::SKYDIVE_BLUE,
                label,
            }])?;
            Ok(text_result("Drew highlight box on screen."))
        }
        "karma_circle" => {
            let cx = rt.to_px_x(get_f32(args, "cx", 500.0));
            let cy = rt.to_px_y(get_f32(args, "cy", 500.0));
            let radius =
                (get_f32(args, "radius", 35.0) / 1000.0) * rt.overlay.width.min(rt.overlay.height) as f32;
            let label = get_opt_str(args, "label");
            rt.overlay.set_annotations(vec![Annotation::Circle {
                cx,
                cy,
                radius,
                color: Rgba::SKYDIVE_GREEN,
                label,
            }])?;
            Ok(text_result("Drew glowing circle on screen."))
        }
        "karma_arrow" => {
            let from_x = rt.to_px_x(get_f32(args, "from_x", 300.0));
            let from_y = rt.to_px_y(get_f32(args, "from_y", 300.0));
            let to_x = rt.to_px_x(get_f32(args, "to_x", 500.0));
            let to_y = rt.to_px_y(get_f32(args, "to_y", 500.0));
            let label = get_opt_str(args, "label");
            rt.overlay.set_annotations(vec![Annotation::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                color: Rgba::SKYDIVE_AMBER,
                label,
            }])?;
            Ok(text_result("Drew arrow on screen."))
        }
        "karma_clear_overlay" => {
            rt.overlay.clear()?;
            Ok(text_result("Cleared overlay."))
        }
        "karma_click" => {
            let action = KarmaAction::Click {
                x: get_f32(args, "x", 500.0),
                y: get_f32(args, "y", 500.0),
                right: get_str(args, "button").eq_ignore_ascii_case("right"),
                double: args.get("double").and_then(|v| v.as_bool()).unwrap_or(false),
                reason: get_str(args, "reason"),
                requires_confirmation: args
                    .get("requires_confirmation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            if safety::needs_confirmation(&action) && !safety::confirm_action(&format!("{:?}", action)) {
                return Ok(text_result("Click denied by user safety confirmation."));
            }
            if let KarmaAction::Click {
                x, y, right, double, ..
            } = action
            {
                let _ = rt.pill.set_state(PillState::Acting);
                let px = rt.to_px_x(x);
                let py = rt.to_px_y(y);
                let _ = rt.overlay.set_annotations(vec![Annotation::Circle {
                    cx: px,
                    cy: py,
                    radius: 26.0,
                    color: Rgba::SKYDIVE_GREEN,
                    label: None,
                }]);
                rt.input.move_smooth(px as i32, py as i32, 280)?;
                if double {
                    rt.input.double_click()?;
                } else {
                    rt.input.click(if right {
                        MouseButton::Right
                    } else {
                        MouseButton::Left
                    })?;
                }
                let _ = rt.pill.set_state(PillState::Idle);
                Ok(text_result(&format!("Clicked ({:.0}, {:.0}).", x, y)))
            } else {
                unreachable!()
            }
        }
        "karma_type_text" => {
            let action = KarmaAction::TypeText {
                text: get_str(args, "text"),
                press_enter: args
                    .get("press_enter")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                reason: get_str(args, "reason"),
                requires_confirmation: args
                    .get("requires_confirmation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            if safety::needs_confirmation(&action) && !safety::confirm_action(&format!("{:?}", action)) {
                return Ok(text_result("Typing denied by user safety confirmation."));
            }
            if let KarmaAction::TypeText {
                text, press_enter, ..
            } = action
            {
                rt.input.type_text(&text)?;
                if press_enter {
                    rt.input.key_tap(VK_RETURN)?;
                }
                Ok(text_result(&format!("Typed {} chars.", text.len())))
            } else {
                unreachable!()
            }
        }
        "karma_hotkey" => {
            let keys: Vec<String> = args
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|k| k.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let action = KarmaAction::Hotkey {
                keys,
                reason: get_str(args, "reason"),
                requires_confirmation: args
                    .get("requires_confirmation")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            };
            if safety::needs_confirmation(&action) && !safety::confirm_action(&format!("{:?}", action)) {
                return Ok(text_result("Hotkey denied by user safety confirmation."));
            }
            if let KarmaAction::Hotkey { keys, .. } = action {
                let vks: Vec<VIRTUAL_KEY> = keys.iter().filter_map(|k| parse_vk(k)).collect();
                if vks.is_empty() {
                    return Err(anyhow!("No valid virtual keys provided"));
                }
                rt.input.hotkey(&vks)?;
                Ok(text_result(&format!("Pressed hotkey {:?}.", keys)))
            } else {
                unreachable!()
            }
        }
        "karma_scroll" => {
            let x = rt.to_px_x(get_f32(args, "x", 500.0));
            let y = rt.to_px_y(get_f32(args, "y", 500.0));
            let delta = args.get("delta").and_then(|v| v.as_i64()).unwrap_or(-240) as i32;
            rt.input.move_smooth(x as i32, y as i32, 180)?;
            rt.input.scroll(delta)?;
            Ok(text_result(&format!("Scrolled {}.", delta)))
        }
        "karma_drag" => {
            let fx = rt.to_px_x(get_f32(args, "from_x", 300.0)) as i32;
            let fy = rt.to_px_y(get_f32(args, "from_y", 300.0)) as i32;
            let tx = rt.to_px_x(get_f32(args, "to_x", 600.0)) as i32;
            let ty = rt.to_px_y(get_f32(args, "to_y", 600.0)) as i32;
            let duration_ms = args.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(400);
            rt.input.drag((fx, fy), (tx, ty), duration_ms)?;
            Ok(text_result("Dragged smoothly."))
        }
        "karma_ui_elements" => {
            let max_items = args.get("max_items").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            let items = uia::scan_foreground_elements(max_items.clamp(1, 120))?;
            if items.is_empty() {
                return Ok(text_result("No named interactive UI elements found in foreground window."));
            }
            let lines: Vec<String> = items.iter().map(|e| e.format_compact()).collect();
            Ok(text_result(&lines.join("\n")))
        }
        other => Err(anyhow!("Unknown KARMA MCP tool: {}", other)),
    }
}

fn text_result(msg: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }]
    })
}

fn parse_vk(name: &str) -> Option<VIRTUAL_KEY> {
    match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(VK_CONTROL),
        "alt" | "menu" => Some(VK_MENU),
        "shift" => Some(VK_SHIFT),
        "win" | "super" | "meta" => Some(VK_LWIN),
        "enter" | "return" => Some(VK_RETURN),
        "esc" | "escape" => Some(VK_ESCAPE),
        "tab" => Some(VK_TAB),
        "space" => Some(VK_SPACE),
        "backspace" | "back" => Some(VK_BACK),
        "delete" | "del" => Some(VK_DELETE),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "up" => Some(VK_UP),
        "down" => Some(VK_DOWN),
        "left" => Some(VK_LEFT),
        "right" => Some(VK_RIGHT),
        "f4" => Some(VK_F4),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_alphanumeric() {
                Some(VIRTUAL_KEY(b as u16))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "karma_status",
            "description": "Get desktop resolution, cursor position, and double-Esc emergency stop status.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "karma_reset_stop",
            "description": "Reset the emergency stop flag after a double-Esc halt.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "karma_capture_screen",
            "description": "Capture the live desktop screen via DXGI Desktop Duplication and return a JPEG image.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "karma_highlight",
            "description": "Draw a translucent rounded highlight box on screen (0..1000 normalized coords).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "label": { "type": "string" }
                },
                "required": ["x", "y", "width", "height"]
            }
        },
        {
            "name": "karma_circle",
            "description": "Draw a glowing green circle on screen (0..1000 normalized coords).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cx": { "type": "number" },
                    "cy": { "type": "number" },
                    "radius": { "type": "number" },
                    "label": { "type": "string" }
                },
                "required": ["cx", "cy", "radius"]
            }
        },
        {
            "name": "karma_arrow",
            "description": "Draw an amber arrow on screen (0..1000 normalized coords).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_x": { "type": "number" },
                    "from_y": { "type": "number" },
                    "to_x": { "type": "number" },
                    "to_y": { "type": "number" },
                    "label": { "type": "string" }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }
        },
        {
            "name": "karma_clear_overlay",
            "description": "Clear all on-screen Direct2D overlay drawings.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "karma_click",
            "description": "Smoothly move cursor and click at normalized (0..1000) coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "button": { "type": "string" },
                    "double": { "type": "boolean" },
                    "reason": { "type": "string" },
                    "requires_confirmation": { "type": "boolean" }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "karma_type_text",
            "description": "Type Unicode text into the focused field.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "press_enter": { "type": "boolean" },
                    "reason": { "type": "string" },
                    "requires_confirmation": { "type": "boolean" }
                },
                "required": ["text"]
            }
        },
        {
            "name": "karma_hotkey",
            "description": "Press a keyboard shortcut chord (e.g. [\"ctrl\", \"c\"]).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "keys": { "type": "array", "items": { "type": "string" } },
                    "reason": { "type": "string" },
                    "requires_confirmation": { "type": "boolean" }
                },
                "required": ["keys"]
            }
        },
        {
            "name": "karma_scroll",
            "description": "Scroll vertically at normalized (0..1000) coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "delta": { "type": "integer" }
                },
                "required": ["delta"]
            }
        },
        {
            "name": "karma_drag",
            "description": "Smoothly drag from (from_x, from_y) to (to_x, to_y) in normalized 0..1000 coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_x": { "type": "number" },
                    "from_y": { "type": "number" },
                    "to_x": { "type": "number" },
                    "to_y": { "type": "number" },
                    "duration_ms": { "type": "integer" }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }
        },
        {
            "name": "karma_ui_elements",
            "description": "Inspect interactive UI elements (Buttons, Edit boxes, Tabs, Links, MenuItems) in the active window with exact normalized (0..1000) center coordinates via Windows UI Automation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_items": { "type": "integer" }
                }
            }
        }
    ])
}
