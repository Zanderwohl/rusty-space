//! Identifiers any machine can mint without asking another.
//!
//! UUID version 7: 48 bits of Unix milliseconds from the local clock, then random bits.
//! Nothing in an id comes from a craft's or an author's name.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// A new id from this machine's clock and random bits.
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// A fixed id, for tests and fixtures.
            pub const fn from_u128(value: u128) -> Self {
                Self(Uuid::from_u128(value))
            }

            pub const fn as_u128(self) -> u128 {
                self.0.as_u128()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self.0)
            }
        }
    };
}

id_type!(
    /// One entry in a [`MissionLog`](crate::MissionLog).
    EventId
);
id_type!(
    /// One craft, from the event that creates it to the event that ends it.
    CraftId
);
id_type!(
    /// Whoever wrote an event. Carried for display and filtering; compilation ignores it.
    AuthorId
);
