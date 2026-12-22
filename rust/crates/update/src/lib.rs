//! NRO structure and author verification.
#![forbid(unsafe_code)]

mod nro;

pub use nro::{nro_author, verify_nro, verify_rust_nro, APP_AUTHOR};
