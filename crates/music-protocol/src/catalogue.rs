//! Bounded catalogue parsing, independent factual verification and pure operation encoding.
//! Completion, ownership and durable workflow policy belong to the caller.

pub mod anchor;
pub mod artwork_update;
pub mod artwork_verification;
pub mod companion_metadata;
pub mod companion_tree;
pub mod identity;
pub mod insert_verification;
pub mod inventory;
pub mod metadata_edit;
pub mod metadata_update;
pub mod metadata_verification;
pub mod mutation;
pub mod playlist_edit;
pub mod prefs;
pub mod presentation;
pub mod removal;
pub mod sqlite;
pub mod title_verification;

/// Whether two group names match under the documented ASCII-case subset of
/// Apple's `IsEqualUText`: equal, or equal ignoring ASCII case when both are
/// ASCII. Never splits delimiters, applies Unicode case folding, or discards
/// whitespace.
pub fn same_ascii_name(left: &str, right: &str) -> bool {
    left == right || (left.is_ascii() && right.is_ascii() && left.eq_ignore_ascii_case(right))
}
