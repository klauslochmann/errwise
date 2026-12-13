pub mod atomic;
pub mod baseline;
pub mod blocks;
pub mod curate;
pub mod exploration;
pub mod git;
pub mod hash;
pub mod health;
pub mod imports;
pub mod model;
pub mod planner;
pub mod providers;
pub mod report;
pub mod review;
pub mod rules;
pub mod scope;
pub mod source;
pub mod units;
pub mod usage;
pub mod validate;
pub mod workspace;

pub use model::PatternId;
pub use review::{
    DedupMode, DedupOptions, MultiReviewOptions, MultiReviewOutcome, MultiReviewer, RefuteMode,
    RefuteOptions, ReviewOptions, ReviewOutcome, Reviewer,
};
pub use scope::{ReviewProfile, ReviewScope};

pub const EXIT_OK: i32 = 0;
pub const EXIT_BLOCKED: i32 = 1;
pub const EXIT_ERROR: i32 = 2;

pub mod gym;
