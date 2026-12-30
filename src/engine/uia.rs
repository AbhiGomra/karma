use anyhow::{Context, Result};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, TreeScope_Subtree,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_EditControlTypeId, UIA_HyperlinkControlTypeId, UIA_ListItemControlTypeId,
    UIA_MenuItemControlTypeId, UIA_TabItemControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
};

/// An interactive UI element discovered via native Windows UI Automation.
#[derive(Debug, Clone)]
pub struct UiElementInfo {
    pub name: String,
    pub control_type: &'static str,
    /// Bounding box in screen pixels.
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// Center coordinate normalized to `0..=1000` (matches KARMA tool coords).
    pub norm_cx: f32,
    pub norm_cy: f32,
}

impl UiElementInfo {
    pub fn format_compact(&self) -> String {
        format!(
            "[{}] \"{}\" center=({:.0},{:.0}) px=({},{}..{},{})",
            self.control_type,
            self.name,
            self.norm_cx,
            self.norm_cy,
            self.left,
            self.top,
            self.right,
            self.bottom
        )
    }
}

/// Scans interactive elements in the active foreground window using `IUIAutomation`.
pub fn scan_foreground_elements(max_items: usize) -> Result<Vec<UiElementInfo>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .context("Failed to create CUIAutomation COM instance")?;

        let hwnd = GetForegroundWindow();
        let root: IUIAutomationElement = if hwnd.0.is_null() {
            automation
                .GetRootElement()
                .context("Failed to get UIA root element")?
        } else {
            automation
                .ElementFromHandle(hwnd)
                .or_else(|_| automation.GetRootElement())
                .context("Failed to obtain UIA element for foreground window")?
        };

        let condition = automation
            .CreateTrueCondition()
            .context("Failed to create UIA true condition")?;

        let array = root
            .FindAll(TreeScope_Subtree, &condition)
            .context("UIA FindAll failed")?;

        let len = array.Length().unwrap_or(0);
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1) as f32;
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(1) as f32;

        let mut results = Vec::new();
        for i in 0..len {
            if results.len() >= max_items {
                break;
            }
            let Ok(elem) = array.GetElement(i) else {
                continue;
            };
            let Ok(ctype_id) = elem.CurrentControlType() else {
                continue;
            };
            let Some(control_type) = control_type_label(ctype_id.0) else {
                continue;
            };
            let Ok(rect) = elem.CurrentBoundingRectangle() else {
                continue;
            };
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width <= 2 || height <= 2 {
                continue;
            }
            let cx = (rect.left + rect.right) as f32 * 0.5;
            let cy = (rect.top + rect.bottom) as f32 * 0.5;
            if cx < 0.0 || cy < 0.0 || cx > screen_w || cy > screen_h {
                continue;
            }
            let name = elem
                .CurrentName()
                .map(|b| b.to_string().trim().to_string())
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }

            results.push(UiElementInfo {
                name,
                control_type,
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
                norm_cx: (cx / screen_w) * 1000.0,
                norm_cy: (cy / screen_h) * 1000.0,
            });
        }

        Ok(results)
    }
}

fn control_type_label(id: i32) -> Option<&'static str> {
    if id == UIA_ButtonControlTypeId.0 {
        Some("Button")
    } else if id == UIA_EditControlTypeId.0 {
        Some("Edit")
    } else if id == UIA_MenuItemControlTypeId.0 {
        Some("MenuItem")
    } else if id == UIA_TabItemControlTypeId.0 {
        Some("TabItem")
    } else if id == UIA_HyperlinkControlTypeId.0 {
        Some("Link")
    } else if id == UIA_ListItemControlTypeId.0 {
        Some("ListItem")
    } else if id == UIA_CheckBoxControlTypeId.0 {
        Some("CheckBox")
    } else if id == UIA_ComboBoxControlTypeId.0 {
        Some("ComboBox")
    } else {
        None
    }
}
