//! Session and bridge identifiers. Display names do not confer access.

use std::{fmt, str::FromStr};

use uuid::Uuid;

use crate::Error;

macro_rules! identifier {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn random() -> Self {
                Self(Uuid::new_v4())
            }
        }
    };
}

identifier!(SessionId);
identifier!(BridgeId);
identifier!(LeaseId);

/// Absolute byte position in one session's projected UTF-8 output.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Offset(pub u64);

impl fmt::Display for Offset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for Offset {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        if (s.starts_with('0') && s.len() > 1) || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::BadCursor);
        }
        s.parse().map(Self).map_err(|_| Error::BadCursor)
    }
}

/// Session aliases and bridge labels share one ASCII grammar.
pub fn is_valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 48
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
