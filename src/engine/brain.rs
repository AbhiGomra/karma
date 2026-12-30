use std::io::Cursor;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, RgbImage};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::capture::Frame;

const DEFAULT_MODEL: &str = "gemini-2.5-flash";
const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
const DEFAULT_OLLAMA_MODEL: &str = "qwen2.5vl";
const MAX_SEND_WIDTH: u32 = 1280;

/// Supported standalone AI backends when not driven by Antigravity via MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrainProvider {
    Auto,
    Gemini,
    Ollama,
}

/// Strongly-typed action produced by the AI brain (coordinates normalized to `0..=1000`).
#[derive(Debug, Clone)]
pub enum KarmaAction {
    Click {
        x: f32,
        y: f32,
        right: bool,
        double: bool,
        reason: String,
        requires_confirmation: bool,
    },
    TypeText {
        text: String,
        press_enter: bool,
        reason: String,
        requires_confirmation: bool,
    },
    Hotkey {
        keys: Vec<String>,
        reason: String,
        requires_confirmation: bool,
    },
    Scroll {
        delta: i32,
        x: f32,
        y: f32,
        reason: String,
    },
    Highlight {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        label: Option<String>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        label: Option<String>,
    },
    Arrow {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        label: Option<String>,
    },
    ClearOverlay,
    Done {
        summary: String,
    },
}

/// Real-time Vision + Tool-Calling brain supporting Gemini Free Tier API & local Ollama.
pub struct GeminiBrain {
    client: Client,
    provider: BrainProvider,
    api_key: String,
    model: String,
    ollama_url: String,
}

impl GeminiBrain {
    /// Initializes the selected provider (`Auto` prefers Gemini when `GEMINI_API_KEY` is set,
    /// otherwise falls back seamlessly to local offline Ollama).
    pub fn from_env(provider: BrainProvider) -> Result<Self> {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(45))
            .build()
            .context("Failed to build HTTP client")?;

        let gemini_key = std::env::var("GEMINI_API_KEY").unwrap_or_default();
        let ollama_url =
            std::env::var("OLLAMA_URL").unwrap_or_else(|_| DEFAULT_OLLAMA_URL.to_string());

        let resolved = match provider {
            BrainProvider::Auto => {
                if !gemini_key.trim().is_empty() {
                    BrainProvider::Gemini
                } else {
                    BrainProvider::Ollama
                }
            }
            other => other,
        };

        let model = match resolved {
            BrainProvider::Gemini => {
                if gemini_key.trim().is_empty() {
                    bail!("GEMINI_API_KEY is not set (use --provider ollama for free local mode, or --mcp for Antigravity)");
                }
                std::env::var("KARMA_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string())
            }
            BrainProvider::Ollama | BrainProvider::Auto => {
                std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| DEFAULT_OLLAMA_MODEL.to_string())
            }
        };

        println!(
            "Brain provider: {:?} | model: {}",
            resolved, model
        );

        Ok(Self {
            client,
            provider: resolved,
            api_key: gemini_key,
            model,
            ollama_url,
        })
    }

    /// Encodes a DXGI BGRA frame into a compact RGB JPEG suitable for low-latency streaming.
    pub fn encode_frame_jpeg(frame: &Frame) -> Result<Vec<u8>> {
        let w = frame.width as usize;
        let h = frame.height as usize;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for chunk in frame.data.chunks_exact(4) {
            rgb.push(chunk[2]); // R
            rgb.push(chunk[1]); // G
            rgb.push(chunk[0]); // B
        }
        let img = RgbImage::from_raw(frame.width, frame.height, rgb)
            .ok_or_else(|| anyhow!("Invalid frame buffer size"))?;

        let resized = if frame.width > MAX_SEND_WIDTH {
            let new_h = ((frame.height as u64 * MAX_SEND_WIDTH as u64) / frame.width as u64)
                .max(1) as u32;
            image::imageops::resize(&img, MAX_SEND_WIDTH, new_h, FilterType::Triangle)
        } else {
            img
        };

        let mut buf = Cursor::new(Vec::new());
        let mut enc = JpegEncoder::new_with_quality(&mut buf, 75);
        enc.encode(
            resized.as_raw(),
            resized.width(),
            resized.height(),
            ColorType::Rgb8.into(),
        )
        .context("JPEG encoding failed")?;
        Ok(buf.into_inner())
    }

    /// Transcribes a WAV audio clip (English/Hindi/Hinglish) using Gemini multimodal audio.
    pub fn transcribe_audio(&self, wav_bytes: &[u8]) -> Result<String> {
        if self.provider != BrainProvider::Gemini {
            bail!("Voice transcription requires Gemini provider (set GEMINI_API_KEY).");
        }
        let audio_b64 = BASE64.encode(wav_bytes);
        let body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": "Transcribe the spoken command accurately. Return ONLY the transcript text, nothing else." },
                    { "inline_data": { "mime_type": "audio/wav", "data": audio_b64 } }
                ]
            }],
            "generation_config": { "temperature": 0.0 }
        });

        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            self.model, self.api_key
        );

        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .context("Failed to send audio transcription request")?;

        let status = resp.status();
        let text = resp.text().context("Failed to read transcription response")?;
        if !status.is_success() {
            bail!("Gemini transcription error ({}): {}", status, text);
        }

        let v: Value = serde_json::from_str(&text).context("Invalid transcription JSON")?;
        let transcript = v
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Ok(transcript)
    }

    /// Sends the current screen frame + user goal + recent action history and returns the next action.
    pub fn decide_next(
        &self,
        goal: &str,
        frame: &Frame,
        history: &[String],
    ) -> Result<KarmaAction> {
        let jpeg = Self::encode_frame_jpeg(frame)?;
        let img_b64 = BASE64.encode(jpeg);

        match self.provider {
            BrainProvider::Ollama => self.decide_ollama(goal, &img_b64, history),
            BrainProvider::Gemini | BrainProvider::Auto => {
                self.decide_gemini(goal, &img_b64, history)
            }
        }
    }

    fn decide_ollama(
        &self,
        goal: &str,
        img_b64: &str,
        history: &[String],
    ) -> Result<KarmaAction> {
        let history_text = if history.is_empty() {
            "None yet.".to_string()
        } else {
            history.join("\n")
        };

        let prompt = format!(
            "You are KARMA, a Windows desktop AI agent. Coordinates are normalized in [0,1000]. \
Respond with STRICT JSON ONLY matching: {{\"name\": \"<tool>\", \"args\": {{...}}}}.\n\
Tools: click(x,y,button,double,reason,requires_confirmation), type_text(text,press_enter,reason,requires_confirmation), \
hotkey(keys,reason,requires_confirmation), scroll(delta,x,y,reason), highlight(x,y,width,height,label), \
circle(cx,cy,radius,label), arrow(from_x,from_y,to_x,to_y,label), clear_overlay(), done(summary).\n\
Goal: {}\nRecent actions:\n{}",
            goal, history_text
        );

        let body = json!({
            "model": self.model,
            "stream": false,
            "format": "json",
            "messages": [{
                "role": "user",
                "content": prompt,
                "images": [img_b64]
            }]
        });

        let url = format!("{}/api/chat", self.ollama_url.trim_end_matches('/'));
        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .with_context(|| {
                format!(
                    "Failed to connect to local Ollama at {}. Make sure Ollama is running (`ollama serve`) and model `{}` is pulled.",
                    self.ollama_url, self.model
                )
            })?;

        let status = resp.status();
        let text = resp.text().context("Failed to read Ollama response body")?;
        if !status.is_success() {
            bail!("Ollama error ({}): {}", status, text);
        }

        let v: Value = serde_json::from_str(&text).context("Invalid Ollama JSON envelope")?;
        let content = v
            .pointer("/message/content")
            .and_then(|c| c.as_str())
            .ok_or_else(|| anyhow!("Ollama response missing message.content: {}", text))?;

        let fc: FunctionCall =
            serde_json::from_str(content).with_context(|| format!("Model returned non-action JSON: {}", content))?;
        parse_action(&fc.name, &fc.args)
    }

    fn decide_gemini(
        &self,
        goal: &str,
        img_b64: &str,
        history: &[String],
    ) -> Result<KarmaAction> {

        let history_text = if history.is_empty() {
            "None yet.".to_string()
        } else {
            history.join("\n")
        };

        let system_prompt = "You are KARMA, a real-time Windows desktop AI agent inspired by ChatGPT Skydive. \
All coordinates MUST be normalized in [0, 1000] where (0,0) is top-left and (1000,1000) is bottom-right. \
Choose EXACTLY ONE tool call per step to make progress toward the user's goal. \
If the user asks to point/show/guide, prefer visual overlay tools (circle, highlight, arrow) before clicking. \
Set requires_confirmation=true for risky actions (deleting files, sending messages/emails, payments, closing unsaved work). \
When the goal is completed, call done(summary).";

        let user_prompt = format!(
            "User goal: {}\n\nRecent actions:\n{}\n\nInspect the attached screenshot and choose the next single tool call.",
            goal, history_text
        );

        let body = json!({
            "system_instruction": { "parts": [{ "text": system_prompt }] },
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": user_prompt },
                    { "inline_data": { "mime_type": "image/jpeg", "data": img_b64 } }
                ]
            }],
            "tools": [{ "function_declarations": tool_declarations() }],
            "tool_config": { "function_calling_config": { "mode": "ANY" } },
            "generation_config": { "temperature": 0.1 }
        });

        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            self.model, self.api_key
        );

        let resp = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .context("Failed to send request to Gemini API")?;

        let status = resp.status();
        let text = resp.text().context("Failed to read Gemini response body")?;
        if !status.is_success() {
            bail!("Gemini API error ({}): {}", status, text);
        }

        let parsed: GeminiResponse =
            serde_json::from_str(&text).context("Failed to parse Gemini JSON response")?;

        let fc = parsed
            .candidates
            .into_iter()
            .flat_map(|c| c.content.parts)
            .find_map(|p| p.function_call)
            .ok_or_else(|| anyhow!("Model did not return a function call: {}", text))?;

        parse_action(&fc.name, &fc.args)
    }
}

#[derive(Deserialize)]
struct GeminiResponse {
    #[serde(default)]
    candidates: Vec<Candidate>,
}

#[derive(Deserialize)]
struct Candidate {
    content: Content,
}

#[derive(Deserialize)]
struct Content {
    #[serde(default)]
    parts: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    #[serde(rename = "functionCall")]
    function_call: Option<FunctionCall>,
}

#[derive(Deserialize, Serialize)]
struct FunctionCall {
    name: String,
    #[serde(default)]
    args: Value,
}

fn f32_arg(v: &Value, key: &str, default: f32) -> f32 {
    v.get(key)
        .and_then(|x| x.as_f64())
        .map(|x| x as f32)
        .unwrap_or(default)
        .clamp(0.0, 1000.0)
}

fn str_arg(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn opt_str_arg(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn bool_arg(v: &Value, key: &str) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
}

fn parse_action(name: &str, args: &Value) -> Result<KarmaAction> {
    match name {
        "click" => Ok(KarmaAction::Click {
            x: f32_arg(args, "x", 500.0),
            y: f32_arg(args, "y", 500.0),
            right: str_arg(args, "button").eq_ignore_ascii_case("right"),
            double: bool_arg(args, "double"),
            reason: str_arg(args, "reason"),
            requires_confirmation: bool_arg(args, "requires_confirmation"),
        }),
        "type_text" => Ok(KarmaAction::TypeText {
            text: str_arg(args, "text"),
            press_enter: bool_arg(args, "press_enter"),
            reason: str_arg(args, "reason"),
            requires_confirmation: bool_arg(args, "requires_confirmation"),
        }),
        "hotkey" => {
            let keys = args
                .get("keys")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|k| k.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            Ok(KarmaAction::Hotkey {
                keys,
                reason: str_arg(args, "reason"),
                requires_confirmation: bool_arg(args, "requires_confirmation"),
            })
        }
        "scroll" => Ok(KarmaAction::Scroll {
            delta: args.get("delta").and_then(|x| x.as_i64()).unwrap_or(-240) as i32,
            x: f32_arg(args, "x", 500.0),
            y: f32_arg(args, "y", 500.0),
            reason: str_arg(args, "reason"),
        }),
        "highlight" => Ok(KarmaAction::Highlight {
            x: f32_arg(args, "x", 100.0),
            y: f32_arg(args, "y", 100.0),
            width: f32_arg(args, "width", 150.0),
            height: f32_arg(args, "height", 80.0),
            label: opt_str_arg(args, "label"),
        }),
        "circle" => Ok(KarmaAction::Circle {
            cx: f32_arg(args, "cx", 500.0),
            cy: f32_arg(args, "cy", 500.0),
            radius: f32_arg(args, "radius", 30.0),
            label: opt_str_arg(args, "label"),
        }),
        "arrow" => Ok(KarmaAction::Arrow {
            from_x: f32_arg(args, "from_x", 300.0),
            from_y: f32_arg(args, "from_y", 300.0),
            to_x: f32_arg(args, "to_x", 500.0),
            to_y: f32_arg(args, "to_y", 500.0),
            label: opt_str_arg(args, "label"),
        }),
        "clear_overlay" => Ok(KarmaAction::ClearOverlay),
        "done" => Ok(KarmaAction::Done {
            summary: str_arg(args, "summary"),
        }),
        other => bail!("Unknown tool call from model: {}", other),
    }
}

fn tool_declarations() -> Value {
    json!([
        {
            "name": "click",
            "description": "Click on a screen coordinate (normalized 0..1000).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "x": { "type": "NUMBER" },
                    "y": { "type": "NUMBER" },
                    "button": { "type": "STRING", "description": "left or right" },
                    "double": { "type": "BOOLEAN" },
                    "reason": { "type": "STRING" },
                    "requires_confirmation": { "type": "BOOLEAN" }
                },
                "required": ["x", "y", "reason"]
            }
        },
        {
            "name": "type_text",
            "description": "Type Unicode text into the currently focused field.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "text": { "type": "STRING" },
                    "press_enter": { "type": "BOOLEAN" },
                    "reason": { "type": "STRING" },
                    "requires_confirmation": { "type": "BOOLEAN" }
                },
                "required": ["text", "reason"]
            }
        },
        {
            "name": "hotkey",
            "description": "Press a keyboard shortcut chord, e.g. [\"ctrl\", \"c\"] or [\"win\"].",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "keys": { "type": "ARRAY", "items": { "type": "STRING" } },
                    "reason": { "type": "STRING" },
                    "requires_confirmation": { "type": "BOOLEAN" }
                },
                "required": ["keys", "reason"]
            }
        },
        {
            "name": "scroll",
            "description": "Scroll vertically at (x, y). Negative delta scrolls down, positive scrolls up.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "delta": { "type": "INTEGER" },
                    "x": { "type": "NUMBER" },
                    "y": { "type": "NUMBER" },
                    "reason": { "type": "STRING" }
                },
                "required": ["delta", "x", "y", "reason"]
            }
        },
        {
            "name": "highlight",
            "description": "Draw a translucent rounded highlight box on screen (0..1000 coords).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "x": { "type": "NUMBER" },
                    "y": { "type": "NUMBER" },
                    "width": { "type": "NUMBER" },
                    "height": { "type": "NUMBER" },
                    "label": { "type": "STRING" }
                },
                "required": ["x", "y", "width", "height"]
            }
        },
        {
            "name": "circle",
            "description": "Draw a glowing circle on screen (0..1000 coords).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "cx": { "type": "NUMBER" },
                    "cy": { "type": "NUMBER" },
                    "radius": { "type": "NUMBER" },
                    "label": { "type": "STRING" }
                },
                "required": ["cx", "cy", "radius"]
            }
        },
        {
            "name": "arrow",
            "description": "Draw an arrow pointing from one normalized coordinate to another.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "from_x": { "type": "NUMBER" },
                    "from_y": { "type": "NUMBER" },
                    "to_x": { "type": "NUMBER" },
                    "to_y": { "type": "NUMBER" },
                    "label": { "type": "STRING" }
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }
        },
        {
            "name": "clear_overlay",
            "description": "Clear all on-screen overlay drawings.",
            "parameters": { "type": "OBJECT", "properties": {} }
        },
        {
            "name": "done",
            "description": "Call when the user's goal is fully accomplished.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "summary": { "type": "STRING" }
                },
                "required": ["summary"]
            }
        }
    ])
}
