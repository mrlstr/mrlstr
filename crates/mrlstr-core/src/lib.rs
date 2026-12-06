//! Shared local domain and storage foundation for Mr. Lister.
//!
//! M0 defines vocabulary and storage entry points, not mutation or permission APIs.

pub mod domain;
pub mod index;
pub mod profile;
pub mod repository;

pub use domain::{Grant, GrantLevel, Item, Kind, List, Space};
