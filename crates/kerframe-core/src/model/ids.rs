//! Opaque string identifiers (`AssetId`, `TrackId`, `ClipId`, `EffectId`) that serialize
//! transparently as JSON strings and implement ordering/hashing for deterministic maps and sets.
//!
//! ```
//! use kerframe_core::{AssetId, ClipId};
//!
//! let asset = AssetId::new("intro");
//! assert_eq!(asset.as_str(), "intro");
//! assert_ne!(ClipId::from("intro"), ClipId::from("intro_2"));
//! ```
use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, schemars::JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

define_id!(
    /// Stable opaque asset identifier, never reused after removal.
    AssetId
);
define_id!(
    /// Stable opaque track identifier.
    TrackId
);
define_id!(
    /// Stable opaque clip identifier, globally unique within a project.
    ClipId
);
define_id!(
    /// Stable opaque effect identifier, globally unique within a project.
    EffectId
);
define_id!(
    /// Stable opaque compound timeline identifier.
    CompoundId
);
define_id!(
    /// Stable opaque transition identifier within a track.
    TransitionId
);
define_id!(
    /// Link-group identifier shared by synchronized audio/video clips.
    LinkGroupId
);
define_id!(
    /// Stable opaque media-bin identifier, never reused after removal.
    MediaBinId
);
define_id!(
    /// Stable opaque timeline marker identifier, never reused after removal.
    MarkerId
);
