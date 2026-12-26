//! Encode in the daemon, using the modes at dispatch time.
use anyhow::{Result, bail, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers as Mods};
use serde::{Deserialize, Serialize};

pub const MAX_INPUT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub code: KeyCode,
    pub modifiers: Mods,
}

impl Key {
    pub fn from_event(event: KeyEvent) -> Option<Self> {
        if event.kind == KeyEventKind::Release
            || matches!(
                event.code,
                KeyCode::Modifier(_) | KeyCode::CapsLock | KeyCode::NumLock | KeyCode::ScrollLock
            )
        {
            return None;
        }
        let mut modifiers = event.modifiers;
        // Windows reports AltGr text with both modifier bits.
        if modifiers.contains(Mods::CONTROL | Mods::ALT) && matches!(event.code, KeyCode::Char(_)) {
            modifiers.remove(Mods::CONTROL | Mods::ALT);
        }
        let code = event.code;
        #[cfg(windows)]
        let code = match code {
            KeyCode::Char(ch) if modifiers.contains(Mods::CONTROL) && !ch.is_ascii() => {
                KeyCode::Char(control_letter(ch))
            }
            _ => code,
        };
        Some(Self { code, modifiers })
    }

    pub fn control(self) -> Option<u8> {
        if !self.modifiers.contains(Mods::CONTROL) || self.modifiers.contains(Mods::ALT) {
            return None;
        }
        let KeyCode::Char(c) = self.code else {
            return None;
        };
        // Unix crossterm reports FS through US as Ctrl+4 through Ctrl+7.
        match c.to_ascii_uppercase() {
            ' ' | '2' => Some(0),
            '3'..='7' => Some(c as u8 - b'3' + 27),
            '?' | '8' => Some(127),
            letter @ '@'..='_' => Some(letter as u8 & 31),
            _ => None,
        }
    }

    pub fn encode(self, application_cursor: bool) -> Result<Vec<u8>> {
        use KeyCode::*;
        let mods = self.modifiers;
        let alt = mods.contains(Mods::ALT);
        let modifier = 1
            + u8::from(mods.contains(Mods::SHIFT))
            + 2 * u8::from(alt)
            + 4 * u8::from(mods.contains(Mods::CONTROL));
        let cursor = |letter: char, ss3: bool| match modifier {
            1 if ss3 => format!("\x1bO{letter}"),
            1 => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{modifier}{letter}"),
        };
        let tilde = |n: u8| {
            if modifier == 1 {
                format!("\x1b[{n}~")
            } else {
                format!("\x1b[{n};{modifier}~")
            }
        };
        let text = match self.code {
            Up => cursor('A', application_cursor),
            Down => cursor('B', application_cursor),
            Right => cursor('C', application_cursor),
            Left => cursor('D', application_cursor),
            Home => cursor('H', application_cursor),
            End => cursor('F', application_cursor),
            F(n @ 1..=4) => cursor(char::from(b'P' + n - 1), true),
            F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
            Insert => tilde(2),
            Delete => tilde(3),
            PageUp => tilde(5),
            PageDown => tilde(6),
            BackTab => "\x1b[Z".into(),
            code => {
                let ch = match code {
                    Enter => '\r',
                    Esc => '\x1b',
                    Backspace => '\x7f',
                    Tab => '\t',
                    Null => '\0',
                    Char(c) if !c.is_control() => self.control().map(char::from).unwrap_or(c),
                    _ => bail!("unsupported key"),
                };
                if alt {
                    format!("\x1b{ch}")
                } else {
                    ch.to_string()
                }
            }
        };
        Ok(text.into_bytes())
    }
}

// Crossterm translates Windows control records to the current layout's
// printable key. Recover the virtual key for Ctrl+C, Ctrl+] etc. before
// interpreting the local prefix. Leave normal text and AltGr untouched.
#[cfg(windows)]
fn control_letter(ch: char) -> char {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{
            GetKeyboardLayout, VK_A, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_Z, VkKeyScanExW,
        },
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };
    let Ok(unit) = u16::try_from(ch as u32) else {
        return ch;
    };
    // SAFETY: mirror the layout used by crossterm. The handle is borrowed
    // and no process ID or input buffer is requested.
    let key = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        VkKeyScanExW(unit, GetKeyboardLayout(thread))
    };
    match (key as u16) & 0xff {
        vk @ VK_A..=VK_Z => char::from(vk as u8),
        VK_OEM_4 => '[',
        VK_OEM_5 => '\\',
        VK_OEM_6 => ']',
        _ => ch,
    }
}

pub fn paste(text: String, bracketed: bool) -> Result<Vec<u8>> {
    ensure!(
        text.len() + if bracketed { 12 } else { 0 } <= MAX_INPUT,
        "paste exceeds 64 KiB"
    );
    if bracketed {
        ensure!(!text.contains("\x1b[201~"), "embedded paste terminator");
        Ok(format!("\x1b[200~{text}\x1b[201~").into_bytes())
    } else {
        Ok(text.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_and_paste_follow_current_modes() {
        let key = |code, modifiers| Key::from_event(KeyEvent::new(code, modifiers)).unwrap();
        let up = key(KeyCode::Up, Mods::NONE);
        assert_eq!(up.encode(false).unwrap(), b"\x1b[A");
        assert_eq!(up.encode(true).unwrap(), b"\x1bOA");
        assert_eq!(
            key(KeyCode::Char('c'), Mods::CONTROL)
                .encode(false)
                .unwrap(),
            [3]
        );
        assert_eq!(key(KeyCode::Char('5'), Mods::CONTROL).control(), Some(29));
        assert_eq!(key(KeyCode::Char(']'), Mods::CONTROL).control(), Some(29));
        assert_eq!(
            key(KeyCode::Char('ї'), Mods::ALT | Mods::CONTROL)
                .encode(false)
                .unwrap(),
            "ї".as_bytes()
        );
        assert_eq!(
            key(KeyCode::Enter, Mods::NONE).encode(false).unwrap(),
            b"\r"
        );
        assert_eq!(
            paste("a\n\x1dd".into(), true).unwrap(),
            b"\x1b[200~a\n\x1dd\x1b[201~"
        );
        assert_eq!(paste("a\n".into(), false).unwrap(), b"a\n");
        assert!(paste("x".repeat(MAX_INPUT), true).is_err());
        assert!(
            Key::from_event(KeyEvent::new_with_kind(
                KeyCode::Enter,
                Mods::NONE,
                KeyEventKind::Release
            ))
            .is_none()
        );
    }
}
