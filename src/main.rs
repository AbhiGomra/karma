mod engine;

use std::time::{Duration, Instant};

use anyhow::Result;
use engine::agent;
use engine::brain::{BrainProvider, GeminiBrain};
use engine::capture::DxgiCapturer;
use engine::input::InputController;
use engine::killswitch::KillSwitch;
use engine::mcp;
use engine::overlay::{Annotation, OverlayHandle, Rgba};
use engine::pill::{PillEvent, PillHandle, PillState};
use engine::uia;
use engine::voice;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--mcp") {
        return mcp::run_mcp_server();
    }

    if args.iter().any(|a| a == "--demo-uia") {
        return run_uia_demo();
    }

    if args.iter().any(|a| a == "--demo-voice") {
        return run_voice_demo();
    }

    if args.iter().any(|a| a == "--voice") {
        return run_voice_agent();
    }

    if args.iter().any(|a| a == "--bar") {
        return run_interactive_bar();
    }

    if let Some(pos) = args.iter().position(|a| a == "--task") {
        let goal = args
            .get(pos + 1)
            .cloned()
            .unwrap_or_else(|| "Highlight the center of the screen".to_string());
        let provider = args
            .iter()
            .position(|a| a == "--provider")
            .and_then(|i| args.get(i + 1))
            .map(|s| match s.to_ascii_lowercase().as_str() {
                "gemini" => BrainProvider::Gemini,
                "ollama" | "local" => BrainProvider::Ollama,
                _ => BrainProvider::Auto,
            })
            .unwrap_or(BrainProvider::Auto);
        return agent::run_task(&goal, provider);
    }

    if args.iter().any(|a| a == "--demo-overlay") {
        run_overlay_demo()
    } else if args.iter().any(|a| a == "--demo-control") {
        run_control_demo()
    } else if args.iter().any(|a| a == "--demo-pill") {
        run_pill_demo()
    } else {
        run_capture_benchmark()
    }
}

fn run_uia_demo() -> Result<()> {
    println!("KARMA — Windows UI Automation (Exact Element Coordinates)");
    let items = uia::scan_foreground_elements(25)?;
    println!("Found {} interactive element(s) in foreground window:", items.len());
    for item in &items {
        println!("  {}", item.format_compact());
    }
    Ok(())
}

fn run_interactive_bar() -> Result<()> {
    println!("KARMA v1.2.0 — Full Interactive Top-Center Skydive Bar");
    println!("Type command + Enter, click Voice waveform (or Ctrl+D), Stop, or × (double-Esc in 1s).");

    let killswitch = KillSwitch::spawn()?;
    let pill = PillHandle::spawn(PillState::Idle)?;
    let mut current = PillState::Idle;

    loop {
        if killswitch.is_triggered() && current != PillState::Stopped {
            current = PillState::Stopped;
            pill.set_state(current)?;
            println!("STOPPED (double-Esc)");
        }

        if let Some(ev) = pill.try_recv_event() {
            match ev {
                PillEvent::ToggleVoice => {
                    killswitch.reset();
                    current = PillState::Listening;
                    pill.set_state(current)?;
                    let rec = voice::record_utterance(
                        Duration::from_secs(10),
                        Duration::from_millis(1200),
                        killswitch.abort_flag(),
                        true,
                    )?;
                    if killswitch.is_triggered() {
                        current = PillState::Stopped;
                        pill.set_state(current)?;
                    } else if rec.detected_speech {
                        current = PillState::Acting;
                        pill.set_state(current)?;
                        if let Ok(brain) = GeminiBrain::from_env(BrainProvider::Gemini) {
                            if let Ok(cmd) = brain.transcribe_audio(&rec.wav_bytes) {
                                if !cmd.is_empty() {
                                    println!("Heard: \"{}\"", cmd);
                                    let _ = agent::run_task(&cmd, BrainProvider::Auto);
                                }
                            }
                        } else {
                            println!("Set GEMINI_API_KEY for live voice transcription, or use MCP mode.");
                        }
                        current = PillState::Idle;
                        pill.set_state(current)?;
                    } else {
                        current = PillState::Idle;
                        pill.set_state(current)?;
                    }
                }
                PillEvent::ToggleText => {
                    killswitch.reset();
                    current = PillState::TextReady;
                    pill.set_state(current)?;
                }
                PillEvent::SubmitText(cmd) => {
                    killswitch.reset();
                    println!("Running inline command: \"{}\"", cmd);
                    current = PillState::Acting;
                    pill.set_state(current)?;
                    if let Err(err) = agent::run_task(&cmd, BrainProvider::Auto) {
                        println!("Task error: {}", err);
                    }
                    current = PillState::Idle;
                    pill.set_state(current)?;
                }
                PillEvent::Stop => {
                    current = PillState::Stopped;
                    pill.set_state(current)?;
                    println!("STOPPED (Stop button)");
                }
                PillEvent::Close => {
                    println!("Closed by user.");
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    pill.close();
    killswitch.close();
    Ok(())
}

fn run_voice_demo() -> Result<()> {
    println!("KARMA v1.0.0 — Phase 6: Native Live Voice Capture (16kHz PCM + VAD)");
    println!("Recording from default microphone for up to 3 seconds (speak now!)...");

    let killswitch = KillSwitch::spawn()?;
    let pill = PillHandle::spawn(PillState::Listening)?;

    let res = voice::record_utterance(
        Duration::from_secs(3),
        Duration::from_millis(900),
        killswitch.abort_flag(),
        true,
    )?;

    pill.set_state(PillState::Idle)?;
    pill.close();
    killswitch.close();

    println!(
        "Voice capture complete | duration={}ms | wav_bytes={} | peak_rms={:.3} | speech_detected={}",
        res.duration_ms,
        res.wav_bytes.len(),
        res.peak_rms,
        res.detected_speech
    );
    Ok(())
}

fn run_voice_agent() -> Result<()> {
    println!("KARMA v1.0.0 — Live Voice Agent Mode");
    let brain = GeminiBrain::from_env(BrainProvider::Gemini)?;
    let killswitch = KillSwitch::spawn()?;
    let pill = PillHandle::spawn(PillState::Listening)?;

    println!("Listening for your command (auto-stops after silence or double-Esc)...");
    let rec = voice::record_utterance(
        Duration::from_secs(12),
        Duration::from_millis(1200),
        killswitch.abort_flag(),
        true,
    )?;

    let stopped = killswitch.is_triggered();
    pill.close();
    killswitch.close();

    if stopped {
        println!("STOPPED by double-Esc.");
        return Ok(());
    }
    if !rec.detected_speech {
        println!("No speech detected. Exiting cleanly.");
        return Ok(());
    }

    let command = brain.transcribe_audio(&rec.wav_bytes)?;
    println!("Heard command: \"{}\"", command);
    if command.is_empty() {
        return Ok(());
    }

    agent::run_task(&command, BrainProvider::Gemini)
}

fn run_pill_demo() -> Result<()> {
    println!("KARMA v1.1.0 — Exact Top-Center Skydive Bar");
    println!("TOP-CENTER pe blue-icon KARMA bar live hai! Type command + Enter, Voice waveform, Ctrl+D, Stop / × (ya double-Esc in 1s).");

    let killswitch = KillSwitch::spawn()?;
    let pill = PillHandle::spawn(PillState::Listening)?;
    let overlay = OverlayHandle::spawn()?;
    let mut current = PillState::Listening;

    let start = Instant::now();
    let max_demo = Duration::from_secs(12);

    while start.elapsed() < max_demo {
        if killswitch.is_triggered() && current != PillState::Stopped {
            current = PillState::Stopped;
            pill.set_state(current)?;
            overlay.clear()?;
            println!("Bar state -> Stopped (double-Esc triggered)");
        }

        if let Some(ev) = pill.try_recv_event() {
            match ev {
                PillEvent::ToggleVoice => {
                    killswitch.reset();
                    current = if current == PillState::Listening {
                        PillState::Idle
                    } else {
                        PillState::Listening
                    };
                    pill.set_state(current)?;
                    println!("Bar state -> {:?}", current);
                }
                PillEvent::ToggleText => {
                    killswitch.reset();
                    current = PillState::TextReady;
                    pill.set_state(current)?;
                    println!("Bar state -> TextReady");
                }
                PillEvent::SubmitText(cmd) => {
                    println!("Submitted inline command: \"{}\"", cmd);
                    current = PillState::Acting;
                    pill.set_state(current)?;
                }
                PillEvent::Stop => {
                    current = PillState::Stopped;
                    pill.set_state(current)?;
                    overlay.clear()?;
                    println!("Bar state -> Stopped (Stop button clicked)");
                }
                PillEvent::Close => {
                    println!("Bar closed by user.");
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    overlay.clear()?;
    overlay.close();
    pill.close();
    killswitch.close();
    println!("Skydive bar demo finished cleanly.");
    Ok(())
}

fn run_control_demo() -> Result<()> {
    println!("KARMA v1.0.0 — Phase 3: Exact Control + Global Double-Esc Kill Switch");

    let killswitch = KillSwitch::spawn()?;
    let input = InputController::new(killswitch.abort_flag());
    let overlay = OverlayHandle::spawn()?;

    let w = overlay.width as f32;
    let h = overlay.height as f32;
    let cx = (w * 0.5) as i32;
    let cy = (h * 0.5) as i32;
    let r = 120;

    let waypoints = [
        (cx - r, cy - r),
        (cx + r, cy - r),
        (cx + r, cy + r),
        (cx - r, cy + r),
        (cx, cy),
    ];

    println!("Global double-Esc kill switch active. Moving cursor smoothly around center...");
    println!("(Press Esc twice within 450ms at any time to emergency-stop!)");

    let mut aborted = false;
    for &(tx, ty) in &waypoints {
        overlay.set_annotations(vec![
            Annotation::Text {
                x: w * 0.5,
                y: h * 0.14,
                text: "KARMA Phase 3 Active — Press Esc twice to STOP".to_string(),
                color: Rgba::SKYDIVE_BLUE,
            },
            Annotation::Circle {
                cx: tx as f32,
                cy: ty as f32,
                radius: 36.0,
                color: Rgba::SKYDIVE_GREEN,
                label: None,
            },
        ])?;

        if let Err(err) = input.move_smooth(tx, ty, 520) {
            println!("STOPPED: {}", err);
            aborted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(120));
        if killswitch.is_triggered() {
            println!("STOPPED: Emergency stop triggered (double-Esc)");
            aborted = true;
            break;
        }
    }

    overlay.clear()?;
    overlay.close();
    killswitch.close();

    if aborted {
        println!("Control demo aborted cleanly by kill switch.");
    } else {
        println!("Control demo complete — cursor moved smoothly & kill switch verified.");
    }
    Ok(())
}

fn run_overlay_demo() -> Result<()> {
    println!("KARMA v1.0.0 — Phase 2: Click-Through Direct2D Screen Overlay Demo");

    let overlay = OverlayHandle::spawn()?;
    let w = overlay.width as f32;
    let h = overlay.height as f32;
    println!("Overlay active at {}x{} (click-through, always-on-top)", w, h);
    println!("Showing Skydive-style visual annotations for 4 seconds...");

    overlay.set_annotations(vec![
        Annotation::HighlightBox {
            x: w * 0.30,
            y: h * 0.25,
            width: w * 0.40,
            height: h * 0.22,
            color: Rgba::SKYDIVE_BLUE,
            label: Some("KARMA Overlay Active (Click-Through)".to_string()),
        },
        Annotation::Circle {
            cx: w * 0.50,
            cy: h * 0.65,
            radius: 68.0,
            color: Rgba::SKYDIVE_GREEN,
            label: Some("Target Element".to_string()),
        },
        Annotation::Arrow {
            from_x: w * 0.24,
            from_y: h * 0.60,
            to_x: w * 0.45,
            to_y: h * 0.64,
            color: Rgba::SKYDIVE_AMBER,
            label: Some("Look here".to_string()),
        },
    ])?;

    std::thread::sleep(Duration::from_secs(4));
    overlay.clear()?;
    overlay.close();

    println!("Overlay demo complete — cleared cleanly.");
    Ok(())
}

fn run_capture_benchmark() -> Result<()> {
    println!("KARMA v1.0.0 — Phase 1: DXGI Live Screen Capture Engine");

    let mut capturer = DxgiCapturer::new()?;
    println!(
        "Initialized DXGI Desktop Duplication: {}x{}",
        capturer.width, capturer.height
    );
    println!("Running 3-second live capture benchmark...");

    let start = Instant::now();
    let duration = Duration::from_secs(3);
    let mut captured_frames: u64 = 0;
    let mut idle_ticks: u64 = 0;
    let mut total_capture_time = Duration::ZERO;

    while start.elapsed() < duration {
        let t0 = Instant::now();
        match capturer.capture_frame(16)? {
            Some(frame) => {
                total_capture_time += t0.elapsed();
                captured_frames += 1;
                if captured_frames == 1 {
                    println!(
                        "First frame captured: {}x{} ({:.2} MB raw BGRA)",
                        frame.width,
                        frame.height,
                        frame.data.len() as f64 / (1024.0 * 1024.0)
                    );
                }
            }
            None => {
                idle_ticks += 1;
            }
        }
    }

    let elapsed_secs = start.elapsed().as_secs_f64();
    let avg_ms = if captured_frames > 0 {
        total_capture_time.as_secs_f64() * 1000.0 / captured_frames as f64
    } else {
        0.0
    };

    println!(
        "Benchmark complete in {:.2}s | updated_frames={} ({:.1} FPS) | unchanged_ticks={} | avg_frame_time={:.2}ms",
        elapsed_secs,
        captured_frames,
        captured_frames as f64 / elapsed_secs,
        idle_ticks,
        avg_ms
    );

    Ok(())
}
