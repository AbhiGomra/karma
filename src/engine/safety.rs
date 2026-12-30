use windows::core::HSTRING;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
};

use crate::engine::brain::KarmaAction;

const RISKY_KEYWORDS: &[&str] = &[
    "delete", "remove", "erase", "format", "uninstall", "shutdown", "restart",
    "send email", "send message", "submit", "checkout", "purchase", "payment",
    "transfer", "drop table",
];

/// Returns `true` when an action should pause for explicit user confirmation.
pub fn needs_confirmation(action: &KarmaAction) -> bool {
    match action {
        KarmaAction::Click {
            requires_confirmation,
            reason,
            ..
        } => *requires_confirmation || text_is_risky(reason),
        KarmaAction::TypeText {
            requires_confirmation,
            reason,
            text,
            press_enter,
        } => {
            *requires_confirmation
                || text_is_risky(reason)
                || (*press_enter && text_is_risky(text))
        }
        KarmaAction::Hotkey {
            keys,
            requires_confirmation,
            reason,
        } => {
            if *requires_confirmation || text_is_risky(reason) {
                return true;
            }
            let lower: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
            let has = |k: &str| lower.iter().any(|x| x == k);
            // Guard destructive system/app chords
            (has("alt") && has("f4"))
                || (has("shift") && (has("delete") || has("del")))
                || (has("ctrl") && has("q"))
        }
        _ => false,
    }
}

fn text_is_risky(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    RISKY_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Prompts the user with a topmost native confirmation dialog (defaults to No).
pub fn confirm_action(summary: &str) -> bool {
    let title = HSTRING::from("KARMA — Safety Confirmation");
    let body = HSTRING::from(format!(
        "KARMA paused before executing a potentially risky action:\n\n{}\n\nAllow this action?",
        summary
    ));
    unsafe {
        let res = MessageBoxW(
            None,
            &body,
            &title,
            MB_YESNO | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND | MB_DEFBUTTON2,
        );
        res == IDYES
    }
}
