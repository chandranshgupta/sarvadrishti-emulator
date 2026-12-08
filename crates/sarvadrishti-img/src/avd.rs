//! AVD configuration reader (`config.ini`, `hardware-qemu.ini`).
//!
//! Do files hain, do kaam hain:
//! - `config.ini` = **user input**, jo AVD Manager likhta hai.
//! - `hardware-qemu.ini` = **generated output**, har launch par defaults +
//!   skin + `config.ini` + CLI ko merge karke banti hai.
//!   Dono `key = value` (ya `key=value`) format me hain, keys case-insensitive.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;

#[derive(Debug)]
pub enum IniError {
    Io(io::Error),
}

impl From<io::Error> for IniError {
    fn from(e: io::Error) -> Self {
        IniError::Io(e)
    }
}

impl fmt::Display for IniError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IniError::Io(e) => write!(f, "cannot read ini: {e}"),
        }
    }
}

impl std::error::Error for IniError {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ini {
    entries: BTreeMap<String, String>,
}

impl Ini {
    pub fn parse(text: &str) -> Self {
        let mut entries = BTreeMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            // Pehla '=' hi separator hai; value me '=' allowed hai.
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                entries.insert(key, v.trim().to_string());
            }
        }
        Self { entries }
    }

    pub fn load(path: &Path) -> Result<Self, IniError> {
        Ok(Self::parse(&std::fs::read_to_string(path)?))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(&key.to_ascii_lowercase()).map(|s| s.as_str())
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get(key).and_then(|v| v.trim().parse().ok())
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(|v| v.trim().parse().ok())
    }

    /// `yes` / `true` / `1` / `on` ko true maano — emulator inhi forms ka use karta hai.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "yes" | "true" | "1" | "on"
            )
        })
    }

    /// `16G`, `512M`, `66m` jaisi disk sizes ko bytes me badlo.
    pub fn get_size_bytes(&self, key: &str) -> Option<u64> {
        parse_size(self.get(key)?)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// Suffix-aware size parser (`K`, `M`, `G`, case-insensitive).
pub fn parse_size(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last()?.to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 1024u64),
        'M' => (&s[..s.len() - 1], 1024 * 1024),
        'G' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        'B' | 'T' => (&s[..s.len() - 1], 1),
        _ => (s, 1),
    };
    num.trim().parse::<u64>().ok().map(|n| n * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spaced_and_compact_forms() {
        let ini = Ini::parse("# comment\nhw.ramSize = 4096\nhw.cpu.ncore=4\nhw.sdCard=yes\n");
        assert_eq!(ini.get_u32("hw.ramsize"), Some(4096));
        assert_eq!(ini.get_u32("HW.CPU.NCORE"), Some(4));
        assert_eq!(ini.get_bool("hw.sdCard"), Some(true));
        // Generated file me kabhi kabhi space wala form milta hai:
        assert_eq!(Ini::parse("hw.ramSize = 576").get_u32("hw.ramSize"), Some(576));
    }

    #[test]
    fn parses_disk_sizes() {
        assert_eq!(parse_size("16G"), Some(16 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("512M"), Some(512 * 1024 * 1024));
        assert_eq!(parse_size("66m"), Some(66 * 1024 * 1024));
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size(""), None);
    }
}
