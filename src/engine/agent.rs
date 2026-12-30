use std::thread;
use std::time::Duration;

use anyhow::Result;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F4, VK_HOME,
    VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

use crate::engine::brain::{BrainProvider, GeminiBrain, KarmaAction};
use crate::engine::capture::{capture_gdi_fallback, is_frame_black, DxgiCapturer};
use crate::engine::input::{InputController, MouseButton};
use crate::engine::killswitch::KillSwitch;
use crate::engine::overlay::{Annotation, OverlayHandle, Rgba};
use crate::engine::pill::{PillEvent, PillHandle, PillState};
use crate::engine::safety;

const MAX_STEPS: usize = 20;

/// Runs a full live KARMA task loop: Capture -> Vision Brain -> Safety Guard -> Overlay/Control.
pub fn run_task(goal: &str, provider: BrainProvider) -> Result<()> {
    println!("KARMA v1.2.0 — Live Agent Mode");
    println!("Goal: {}", goal);
    println!("(Press Esc twice or click Stop on the bar to abort instantly!)");

    let brain = GeminiBrain::from_env(provider)?;
    let mut capturer = DxgiCapturer::new()?;
    let killswitch = KillSwitch::spawn()?;
    let input = InputController::new(killswitch.abort_flag());
    let overlay = OverlayHandle::spawn()?;
    let pill = PillHandle::spawn(PillState::Acting)?;

    let w = overlay.width as f32;
    let h = overlay.height as f32;
    let to_px_x = |nx: f32| (nx / 1000.0) * w;
    let to_px_y = |ny: f32| (ny / 1000.0) * h;

    let mut history: Vec<String> = Vec::new();
    let mut last_frame = None;

    for step in 1..=MAX_STEPS {
        if check_stopped(&killswitch, &pill)? {
            println!("STOPPED by user.");
            pill.set_state(PillState::Stopped)?;
            overlay.clear()?;
            break;
        }

        // Capture a fresh non-black frame (DXGI primary, GDI BitBlt fallback)
        let frame = match capturer.capture_frame(200)? {
            Some(f) if !is_frame_black(&f) => {
                last_frame = Some(f.clone());
                f
            }
            _ => match &last_frame {
                Some(f) => f.clone(),
                None => {
                    let f = capture_gdi_fallback()?;
                    last_frame = Some(f.clone());
                    f
                }
            },
        };

        let action = brain.decide_next(goal, &frame, &history)?;
        println!("[Step {}/{}] {:?}", step, MAX_STEPS, action);

        if check_stopped(&killswitch, &pill)? {
            println!("STOPPED before executing action.");
            pill.set_state(PillState::Stopped)?;
            overlay.clear()?;
            break;
        }

        if safety::needs_confirmation(&action) {
            let desc = format!("{:?}", action);
            if !safety::confirm_action(&desc) {
                println!("Action denied by user safety confirmation.");
                history.push(format!("Step {} DENIED by user: {}", step, desc));
                continue;
            }
        }

        match action {
            KarmaAction::Click {
                x,
                y,
                right,
                double,
                reason,
                ..
            } => {
                let px = to_px_x(x);
                let py = to_px_y(y);
                overlay.set_annotations(vec![Annotation::Circle {
                    cx: px,
                    cy: py,
                    radius: 26.0,
                    color: Rgba::SKYDIVE_GREEN,
                    label: None,
                }])?;
                input.move_smooth(px as i32, py as i32, 320)?;
                if double {
                    input.double_click()?;
                } else {
                    input.click(if right {
                        MouseButton::Right
                    } else {
                        MouseButton::Left
                    })?;
                }
                history.push(format!("Clicked ({:.0},{:.0}) — {}", x, y, reason));
            }
            KarmaAction::TypeText {
                text,
                press_enter,
                reason,
                ..
            } => {
                input.type_text(&text)?;
                if press_enter {
                    input.key_tap(VK_RETURN)?;
                }
                history.push(format!("Typed '{}' (enter={}) — {}", text, press_enter, reason));
            }
            KarmaAction::Hotkey { keys, reason, .. } => {
                let vks: Vec<VIRTUAL_KEY> = keys.iter().filter_map(|k| parse_vk(k)).collect();
                if !vks.is_empty() {
                    input.hotkey(&vks)?;
                }
                history.push(format!("Pressed hotkey {:?} — {}", keys, reason));
            }
            KarmaAction::Scroll {
                delta, x, y, reason,
            } => {
                input.move_smooth(to_px_x(x) as i32, to_px_y(y) as i32, 200)?;
                input.scroll(delta)?;
                history.push(format!("Scrolled {} at ({:.0},{:.0}) — {}", delta, x, y, reason));
            }
            KarmaAction::Highlight {
                x,
                y,
                width,
                height,
                label,
            } => {
                overlay.set_annotations(vec![Annotation::HighlightBox {
                    x: to_px_x(x),
                    y: to_px_y(y),
                    width: to_px_x(width),
                    height: to_px_y(height),
                    color: Rgba::SKYDIVE_BLUE,
                    label,
                }])?;
                history.push(format!("Highlighted box ({:.0},{:.0})", x, y));
            }
            KarmaAction::Circle {
                cx,
                cy,
                radius,
                label,
            } => {
                overlay.set_annotations(vec![Annotation::Circle {
                    cx: to_px_x(cx),
                    cy: to_px_y(cy),
                    radius: (radius / 1000.0) * h.min(w),
                    color: Rgba::SKYDIVE_GREEN,
                    label,
                }])?;
                history.push(format!("Circled ({:.0},{:.0})", cx, cy));
            }
            KarmaAction::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                label,
            } => {
                overlay.set_annotations(vec![Annotation::Arrow {
                    from_x: to_px_x(from_x),
                    from_y: to_px_y(from_y),
                    to_x: to_px_x(to_x),
                    to_y: to_px_y(to_y),
                    color: Rgba::SKYDIVE_AMBER,
                    label,
                }])?;
                history.push(format!(
                    "Drew arrow ({:.0},{:.0})->({:.0},{:.0})",
                    from_x, from_y, to_x, to_y
                ));
            }
            KarmaAction::ClearOverlay => {
                overlay.clear()?;
                history.push("Cleared overlay".to_string());
            }
            KarmaAction::Done { summary } => {
                println!("DONE: {}", summary);
                pill.set_state(PillState::Idle)?;
                thread::sleep(Duration::from_secs(2));
                overlay.clear()?;
                break;
            }
        }

        thread::sleep(Duration::from_millis(250));
    }

    overlay.close();
    pill.close();
    killswitch.close();
    Ok(())
}

fn check_stopped(killswitch: &KillSwitch, pill: &PillHandle) -> Result<bool> {
    if killswitch.is_triggered() {
        return Ok(true);
    }
    while let Some(ev) = pill.try_recv_event() {
        if matches!(ev, PillEvent::Stop | PillEvent::Close) {
            return Ok(true);
        }
    }
    Ok(false)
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
