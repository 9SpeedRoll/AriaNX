//! Application translations and virtual keyboard behavior.
#![forbid(unsafe_code)]
mod catalog;
pub use catalog::*;
mod keyboard;
mod keys;
mod legends;
pub use keyboard::*;
pub use keys::Key;
pub use legends::KEYBOARD_LOCALES;
mod layout;
pub use layout::*;
mod frontend;
pub use frontend::on_off;
