// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reference-counted, validated cross-boundary domain identifiers.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, de};

/// Validation failure when constructing or deserializing a domain identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    /// Identifier is empty or contains only whitespace characters.
    Empty,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("identifier must not be empty or whitespace-only"),
        }
    }
}

impl std::error::Error for IdError {}

fn validate_non_empty(raw: &str) -> Result<(), IdError> {
    if raw.trim().is_empty() {
        Err(IdError::Empty)
    } else {
        Ok(())
    }
}

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(Arc<str>);

        impl $name {
            /// Creates a validated identifier backed by an atomically reference-counted slice.
            pub fn new(raw: impl AsRef<str>) -> Result<Self, IdError> {
                let s = raw.as_ref();
                validate_non_empty(s)?;
                Ok(Self(Arc::from(s)))
            }

            /// Returns the underlying string slice.
            #[inline]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Returns `true` when two identifiers share the exact same heap allocation.
            #[inline]
            pub fn ptr_eq(&self, other: &Self) -> bool {
                Arc::ptr_eq(&self.0, &other.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), self.as_str())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            #[inline]
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Deref for $name {
            type Target = str;

            #[inline]
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            #[inline]
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                validate_non_empty(&value)?;
                Ok(Self(Arc::from(value)))
            }
        }

        impl TryFrom<Arc<str>> for $name {
            type Error = IdError;

            fn try_from(value: Arc<str>) -> Result<Self, Self::Error> {
                validate_non_empty(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for Arc<str> {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let cow = Cow::<'de, str>::deserialize(deserializer)?;
                validate_non_empty(&cow).map_err(de::Error::custom)?;
                Ok(Self(match cow {
                    Cow::Borrowed(s) => Arc::from(s),
                    Cow::Owned(s) => Arc::from(s),
                }))
            }
        }
    };
}

define_id!(
    /// Identity of an external surface, messaging account, peripheral trigger, remote node, or plugin.
    SourceId
);

define_id!(
    /// Content-addressed identifier of a binary asset stored in `BlobStore`.
    BlobId
);

define_id!(
    /// Identifier of a background execution unit (`Capability` or `SubTask`) in `WorkerPool`.
    JobId
);

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{IdError, SourceId};

    #[test]
    fn rejects_empty_and_whitespace_ids() {
        assert_eq!(SourceId::new(""), Err(IdError::Empty));
        assert_eq!(SourceId::new("   \t\n "), Err(IdError::Empty));
        assert!(serde_json::from_str::<SourceId>("\"\"").is_err());
        assert!(serde_json::from_str::<SourceId>("\"   \"").is_err());
    }

    #[test]
    fn clone_shares_allocation_and_borrows_as_str() {
        let Ok(id) = SourceId::new("cli:macbook") else {
            panic!("valid SourceId must succeed");
        };
        let cloned = id.clone();
        assert!(id.ptr_eq(&cloned));

        let mut table = HashMap::new();
        table.insert(id, 42_u32);
        assert_eq!(table.get("cli:macbook"), Some(&42));
    }
}
