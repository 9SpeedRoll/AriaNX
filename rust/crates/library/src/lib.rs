//! Saved hosts, favorites, application pages and launcher targets.
#![forbid(unsafe_code)]
mod hosts;
pub use hosts::*;
mod library;
pub use library::*;
mod page;
pub use page::*;
mod launch;
pub use launch::*;
