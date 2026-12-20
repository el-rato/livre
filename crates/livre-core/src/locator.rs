//! Positions in a book that survive font, size and window changes.

use std::fmt;
use std::str::FromStr;

/// A stable reading position. Stored as text (`epub:3:1820`), never as a page number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locator {
    /// Spine document index and byte offset into that chapter's plain text.
    Epub { spine: usize, offset: usize },
}

impl Locator {
    pub const START: Locator = Locator::Epub {
        spine: 0,
        offset: 0,
    };
}

impl fmt::Display for Locator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Locator::Epub { spine, offset } => write!(f, "epub:{spine}:{offset}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid locator: {0:?}")]
pub struct LocatorError(String);

impl FromStr for Locator {
    type Err = LocatorError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || LocatorError(s.to_string());
        let mut parts = s.split(':');
        match parts.next() {
            Some("epub") => {
                let spine = parts.next().and_then(|p| p.parse().ok()).ok_or_else(err)?;
                let offset = parts.next().and_then(|p| p.parse().ok()).ok_or_else(err)?;
                Ok(Locator::Epub { spine, offset })
            }
            _ => Err(err()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects_garbage() {
        let loc = Locator::Epub {
            spine: 3,
            offset: 1820,
        };
        assert_eq!(loc.to_string(), "epub:3:1820");
        assert_eq!("epub:3:1820".parse::<Locator>().unwrap(), loc);
        assert!("epub:x:1".parse::<Locator>().is_err());
        assert!("pdf:1".parse::<Locator>().is_err());
    }
}
