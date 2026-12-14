//! Read-only discovery and import of provider configurations written by local
//! AI coding agents and managers.
//!
//! The importer is deliberately closed-world: [`sources::sources`] is the
//! only allow-list, every reader opens one fixed path, and no secret ever
//! leaves a [`model::RawCandidate`]. Preview DTOs carry credential presence
//! only; the commit path re-reads the source and writes the secret directly
//! to the OS keychain through the existing account creation saga.

pub mod coordinator;
pub mod model;
pub mod normalize;
pub mod paths;
pub mod sources;
