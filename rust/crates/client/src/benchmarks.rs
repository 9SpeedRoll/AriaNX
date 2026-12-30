//! Saved benchmark results: parsing, charts and the library outside a stream.
#[cfg(any(test, target_os = "horizon", feature = "stream-hud"))]
pub(crate) mod chart;
// Other clients save and read runs in the stream but have no library page.
#[cfg_attr(not(any(test, target_os = "horizon")), allow(dead_code))]
pub(crate) mod library;
#[cfg(any(test, target_os = "horizon"))]
pub(crate) mod page;
pub(crate) mod results;
mod rows;
#[cfg(test)]
pub(crate) mod tests;
