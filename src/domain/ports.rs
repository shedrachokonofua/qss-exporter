//! Switch port model and QSS key coercions.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortKind {
    Rj45,
    Sfp28,
    Lag,
}

impl PortKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rj45 => "rj45",
            Self::Sfp28 => "sfp28",
            Self::Lag => "lag",
        }
    }
}

/// Returns the fixed physical kind for a port number.
pub const fn port_kind(port: u8) -> Option<PortKind> {
    match port {
        1..=8 => Some(PortKind::Rj45),
        9..=16 => Some(PortKind::Sfp28),
        17..=24 => Some(PortKind::Lag),
        _ => None,
    }
}

/// Parses the trailing decimal integer from a QSS array-element key.
pub fn parse_port_key(key: &str) -> Option<u8> {
    let digits = key
        .trim()
        .rsplit_once(|c: char| !c.is_ascii_digit())
        .map_or(key.trim(), |(_, tail)| tail);
    if digits.is_empty() {
        return None;
    }
    let value = digits.parse::<u16>().ok()?;
    (1..=64).contains(&value).then_some(value as u8)
}
