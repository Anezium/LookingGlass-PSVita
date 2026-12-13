//! The title menu is the only owner of the release check. Host tests use
//! ordinary directories and never execute the downloaded application.
mod messages;
mod package;
mod release;
#[cfg(all(target_os = "vita", feature = "vita_updater"))]
mod vita;
#[cfg(all(target_os = "vita", feature = "vita_updater"))]
pub(crate) use vita::{dialog_active, Check};

#[cfg(test)]
mod tests;
