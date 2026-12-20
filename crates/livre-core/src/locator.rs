//! Positions in a book that survive font, size and window changes.

use std::fmt;
use std::str::FromStr;

/// A stable reading position. Stored as text (`epub:3:1820`), never as a page number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locator {
    /// Spine document index and byte offset into that chapter's plain text.
    Epub { spine: usize, offset: usize },
    /// PDF page index, and how far down that page the view starts, in
    /// thousandths of its height (0 = top; used by continuous scrolling).
    Pdf { page: usize, y: u16 },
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
            Locator::Pdf { page, y } => write!(f, "pdf:{page}:{y}"),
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
            Some("pdf") => {
                let page = parts.next().and_then(|p| p.parse().ok()).ok_or_else(err)?;
                // The offset is optional: "pdf:12" means the top of page 12.
                let y = match parts.next() {
                    Some(y) => y.parse::<u16>().map_err(|_| err())?.min(1000),
                    None => 0,
                };
                Ok(Locator::Pdf { page, y })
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
        assert!("mobi:1".parse::<Locator>().is_err());

        let pdf = Locator::Pdf { page: 41, y: 250 };
        assert_eq!(pdf.to_string(), "pdf:41:250");
        assert_eq!("pdf:41:250".parse::<Locator>().unwrap(), pdf);
        assert_eq!(
            "pdf:7".parse::<Locator>().unwrap(),
            Locator::Pdf { page: 7, y: 0 }
        );
        assert!("pdf:x".parse::<Locator>().is_err());
    }
}
