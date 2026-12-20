//! Verified stages of Studio's file stabilization pipelines.
//!
//! Each numerical primitive requires inputs prepared for its own stage. They do not
//! establish camera qualification or provide complete Studio stabilization.

mod axes;
mod gravity;
mod orientation;
mod poses;
mod prefilter;
mod projection;
mod timing;
pub use axes::{StudioAxes, StudioGyro};
pub use gravity::filter_box_gravity;
pub use orientation::{
    correct_box_gravity, correct_short_gravity, integrate_box_gyro, StudioOrientation,
};
pub use poses::{StudioPoseStatus, StudioPoseTrack};
pub use prefilter::{StudioGyroPrefilter, StudioGyroSample};
pub(crate) use projection::dual_mount;
pub use projection::{project_v6, StudioV6Readout};
pub use timing::{StudioBatch, StudioFilter, StudioReadout};
