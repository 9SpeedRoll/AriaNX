//! GameStream wire protocol for Artemis. The caller supplies transport and credentials.
//! Ported from libgamestream (Moonlight Embedded, copyright 2015–2017 Iwan Timmer)
//! and the host and remote access modules of Artemis-Switch.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
use alloc::string::String;
use core::fmt;

mod capabilities;
mod commands;
pub mod connection_test;
mod info;
mod launch;
mod pair;
mod probe;
mod request;
mod session;
mod xml;

pub use capabilities::*;
pub use commands::*;
pub use info::*;
pub use launch::*;
pub use pair::*;
pub use probe::*;
pub use request::*;
pub use session::*;
pub use xml::*;

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    ResponseTooLarge,
    InvalidXml,
    InvalidField(&'static str),
    Host { code: i32, message: String },
    Rejected(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ResponseTooLarge => f.write_str("Host response too large"),
            Self::InvalidXml => f.write_str("Invalid GameStream XML"),
            Self::InvalidField(name) => write!(f, "Missing or invalid field {name}"),
            Self::Host { code, message } => write!(f, "GameStream error {code}: {message}"),
            Self::Rejected(message) => f.write_str(message),
        }
    }
}

impl core::error::Error for Error {}
