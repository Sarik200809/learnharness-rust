//! LearnHarness domain types and pure logic.
//!
//! Mirrors `learnharness/src/core/`. No IO, no async, no UI. Every type that
//! maps a TS contract names its source file.

pub mod chat;
pub mod ids;
pub mod messages;
pub mod plan;
pub mod question;
pub mod themes;
pub mod time;
pub mod title;
pub mod settings;
