//! Remote providers: the cloud services whose models Pumas describes
//! (ADR 0018 sections 3 to 5).
//!
//! Each enabled provider has a catalog here, beside the library and never in
//! it: no library row, volume or file operation sees a remote model.

pub mod catalog;
pub mod cost;
mod document;
mod gemini;
mod price_list;
pub mod pricing;
pub mod requests;
mod service;
mod settings;
mod sharing;
mod transport;

pub use service::*;
pub use settings::{OwnerPrice, OwnerPriceMode};
pub use sharing::{same_site, SharedWith, SharingProvider};
