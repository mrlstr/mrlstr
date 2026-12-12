//! Shared local domain and storage foundation for Mr. Lister.
//!
//! Manifest validation and format policy are implemented; mutation and permission
//! APIs beyond the format write gate remain later M1 tickets.

#![forbid(unsafe_code)]

pub mod document;
pub mod domain;
pub mod error;
pub mod format;
pub mod index;
pub mod manifest;
pub mod profile;
pub mod repository;
pub mod slug;
pub mod space;

pub use document::{ContextEntryDocument, FieldValue, ItemDocument};
pub use domain::{Grant, GrantLevel, Item, Kind, List, Space};
pub use error::Error;
pub use format::FormatState;
pub use manifest::{
    Author, CommitTemplate, FORMAT, Field, FieldType, ListManifest, ProfileManifest, SpaceManifest,
    SpaceReference,
};
