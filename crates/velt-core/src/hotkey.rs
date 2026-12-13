//! Validated, compact global shortcut preferences; no windowing calls.

use std::fmt;

/// Win32 modifier bits and an alphanumeric or F1–F12 virtual key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyConfig {
    modifiers: u8,
    key: u8,
}

impl HotkeyConfig {
    pub const ALT: u8 = 1;
    pub const CTRL: u8 = 2;
    pub const SHIFT: u8 = 4;
    pub const WIN: u8 = 8;

    pub fn new(modifiers: u8, key: u16) -> Option<Self> {
        if modifiers == 0
            || modifiers & !15 != 0
            || !matches!(key, 0x30..=0x39 | 0x41..=0x5A | 0x70..=0x7B)
        {
            return None;
        }
        Some(Self {
            modifiers,
            key: key as u8,
        })
    }

    pub fn modifiers(self) -> u8 {
        self.modifiers
    }
    pub fn key(self) -> u16 {
        self.key as u16
    }

    /// JSON encoding: modifier bits above the low virtual-key byte.
    pub fn encode(self) -> u32 {
        ((self.modifiers as u32) << 8) | self.key as u32
    }

    pub fn decode(encoded: u32) -> Option<Self> {
        if encoded & !0xFFF != 0 {
            return None;
        }
        Self::new((encoded >> 8) as u8, (encoded & 0xFF) as u16)
    }
}

impl fmt::Display for HotkeyConfig {
    #[inline(never)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, label) in [
            (Self::CTRL, "Ctrl+"),
            (Self::ALT, "Alt+"),
            (Self::SHIFT, "Shift+"),
            (Self::WIN, "Win+"),
        ] {
            if self.modifiers & flag != 0 {
                f.write_str(label)?;
            }
        }
        if self.key >= 0x70 {
            write!(f, "F{}", self.key - 0x6F)
        } else {
            write!(f, "{}", self.key as char)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_shortcuts_round_trip_and_format() {
        for modifiers in 1..=15 {
            for key in (0x30..=0x39).chain(0x41..=0x5A).chain(0x70..=0x7B) {
                let hotkey = HotkeyConfig::new(modifiers, key).unwrap();
                assert_eq!(HotkeyConfig::decode(hotkey.encode()), Some(hotkey));
            }
        }
        assert_eq!(
            HotkeyConfig::new(3, 0x4D).unwrap().to_string(),
            "Ctrl+Alt+M"
        );
        assert_eq!(
            HotkeyConfig::new(15, 0x7B).unwrap().to_string(),
            "Ctrl+Alt+Shift+Win+F12"
        );
        assert_eq!(HotkeyConfig::new(4, 0x30).unwrap().to_string(), "Shift+0");
    }

    #[test]
    fn bare_keys_unknown_bits_and_non_primary_keys_are_rejected() {
        for encoded in [0, 0x4D, 0x1000, 0x1_034D, u32::MAX, 0x31B, 0x310, 0x37C] {
            assert!(HotkeyConfig::decode(encoded).is_none());
        }
        assert!(HotkeyConfig::new(16, 0x4D).is_none());
        assert!(HotkeyConfig::new(3, 0x14D).is_none());
    }
}
