use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// Mouse buttons supported by `InputController`.
#[derive(Debug, Clone, Copy)]
pub enum MouseButton {
    Left,
    Right,
}

/// Native Windows `SendInput` controller with cooperative emergency-stop checks.
pub struct InputController {
    screen_w: f64,
    screen_h: f64,
    abort: Arc<AtomicBool>,
}

impl InputController {
    /// Creates a controller bound to the primary monitor and shared abort flag.
    pub fn new(abort: Arc<AtomicBool>) -> Self {
        let (screen_w, screen_h) = unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN).max(1) as f64,
                GetSystemMetrics(SM_CYSCREEN).max(1) as f64,
            )
        };
        Self {
            screen_w,
            screen_h,
            abort,
        }
    }

    fn ensure_not_aborted(&self) -> Result<()> {
        if self.abort.load(Ordering::SeqCst) {
            bail!("Emergency stop triggered (double-Esc)");
        }
        Ok(())
    }

    /// Returns the current cursor position in screen pixels.
    pub fn cursor_pos(&self) -> Result<(i32, i32)> {
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt)?;
        }
        Ok((pt.x, pt.y))
    }

    /// Immediately moves the cursor to `(x, y)` in screen pixels.
    pub fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.ensure_not_aborted()?;
        let nx = ((x.clamp(0, self.screen_w as i32 - 1) as f64) * 65535.0 / (self.screen_w - 1.0).max(1.0)).round() as i32;
        let ny = ((y.clamp(0, self.screen_h as i32 - 1) as f64) * 65535.0 / (self.screen_h - 1.0).max(1.0)).round() as i32;

        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        self.send(&[input])
    }

    /// Smoothly moves the cursor to `(target_x, target_y)` with ease-in-out timing.
    /// Aborts immediately if the kill switch is triggered mid-motion.
    pub fn move_smooth(&self, target_x: i32, target_y: i32, duration_ms: u64) -> Result<()> {
        self.ensure_not_aborted()?;
        let (start_x, start_y) = self.cursor_pos()?;
        if duration_ms == 0 {
            return self.move_to(target_x, target_y);
        }

        let total = Duration::from_millis(duration_ms);
        let start = Instant::now();
        let step_sleep = Duration::from_millis(8);

        loop {
            self.ensure_not_aborted()?;
            let elapsed = start.elapsed();
            let t = (elapsed.as_secs_f64() / total.as_secs_f64()).clamp(0.0, 1.0);
            // Smoothstep curve for natural Skydive-like pointer motion
            let eased = t * t * (3.0 - 2.0 * t);

            let cx = start_x as f64 + (target_x - start_x) as f64 * eased;
            let cy = start_y as f64 + (target_y - start_y) as f64 * eased;
            self.move_to(cx.round() as i32, cy.round() as i32)?;

            if t >= 1.0 {
                break;
            }
            thread::sleep(step_sleep);
        }

        Ok(())
    }

    /// Performs a single click at the current cursor position.
    pub fn click(&self, button: MouseButton) -> Result<()> {
        self.ensure_not_aborted()?;
        let (down_flag, up_flag) = match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        };
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: down_flag,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: up_flag,
                        ..Default::default()
                    },
                },
            },
        ];
        self.send(&inputs)
    }

    /// Performs a double left-click at the current cursor position.
    pub fn double_click(&self) -> Result<()> {
        self.click(MouseButton::Left)?;
        thread::sleep(Duration::from_millis(45));
        self.click(MouseButton::Left)
    }

    /// Scrolls vertically (`delta > 0` scrolls up, `delta < 0` scrolls down; 120 = one notch).
    pub fn scroll(&self, delta: i32) -> Result<()> {
        self.ensure_not_aborted()?;
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    mouseData: delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    ..Default::default()
                },
            },
        };
        self.send(&[input])
    }

    /// Smoothly drags with the left button held from `from` to `to`.
    pub fn drag(&self, from: (i32, i32), to: (i32, i32), duration_ms: u64) -> Result<()> {
        self.move_to(from.0, from.1)?;
        self.ensure_not_aborted()?;
        let down = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTDOWN,
                    ..Default::default()
                },
            },
        };
        self.send(&[down])?;
        let move_res = self.move_smooth(to.0, to.1, duration_ms);
        // Always release left button even if aborted mid-drag.
        let up = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTUP,
                    ..Default::default()
                },
            },
        };
        let _ = self.send(&[up]);
        move_res
    }

    /// Types arbitrary Unicode text (supports English, Hindi, symbols, etc.).
    pub fn type_text(&self, text: &str) -> Result<()> {
        for unit in text.encode_utf16() {
            self.ensure_not_aborted()?;
            let inputs = [
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
            ];
            self.send(&inputs)?;
        }
        Ok(())
    }

    /// Presses and releases a single virtual key.
    pub fn key_tap(&self, vk: VIRTUAL_KEY) -> Result<()> {
        self.hotkey(&[vk])
    }

    /// Presses a chord of virtual keys in order, then releases them in reverse order.
    pub fn hotkey(&self, keys: &[VIRTUAL_KEY]) -> Result<()> {
        self.ensure_not_aborted()?;
        let mut inputs = Vec::with_capacity(keys.len() * 2);
        for &vk in keys {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        ..Default::default()
                    },
                },
            });
        }
        for &vk in keys.iter().rev() {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            });
        }
        self.send(&inputs)
    }

    fn send(&self, inputs: &[INPUT]) -> Result<()> {
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent != inputs.len() as u32 {
            bail!(
                "SendInput delivered {}/{} events",
                sent,
                inputs.len()
            );
        }
        Ok(())
    }
}
