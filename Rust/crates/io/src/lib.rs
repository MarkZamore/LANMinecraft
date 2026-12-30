mod files;
mod http;
mod limits;
mod rate;
pub use files::{
    guard_directory, guard_existing_parents, parents as guard_parents, safe_join, write_atomic,
};
pub use http::{Http, HttpFailure};
pub use limits::{Capacity, Limits};
pub use rate::{TransferRate, decimal_separator};
/// Player-owned documents and peer protocol advance together. Distribution
/// catalogs, layout markers, pack receipts and updater manifests are independent.
pub const PORTABLE_FORMAT: u32 = 12;
